//! Waters the garden zone by zone through an Eve Aqua and a Gardena water distributor.
//!
//! One loop, one thing at a time: something happens, the controller decides, the daemon does it.

mod controller;
mod panel;
mod program;
mod sprinkler;
mod state;
mod valve;

use std::{
	future,
	net::{IpAddr, Ipv4Addr},
	path::PathBuf,
	time::{Duration, Instant},
};

use controller::{Controller, Effect, Input, Timing, View, ZoneView};
use log::{error, info, warn};
use panel::{Panel, Plumbing, Write};
use shared::{Bridge, BridgeConfig, Result};
use state::{State, Store};
use tokio::{
	signal::unix::{SignalKind, signal},
	sync::mpsc,
};

/// An hour per zone, until it is changed in Home.
const DEFAULT_ZONE_SECONDS: u32 = 3600;

/// HomeKit gets the answer to its own write before it hears anything new from us.
const SETTLE: Duration = Duration::from_millis(250);

/// How long HomeKit is still served after the last thing we told it, so that it is really sent before we exit.
const LINGER: Duration = Duration::from_secs(2);

#[tokio::main]
async fn main() -> Result<()> {
	// Port, device id and data folder must differ from every other bridge on this host.
	let bridge = Bridge::start(BridgeConfig {
		name: String::from("Irrigation"),
		serial_number: String::from("IRRIGATIONBRIDGE0"),
		pin: [2, 2, 2, 3, 3, 4, 4, 4],
		host: IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
		port: 32001,
		device_id: [10, 20, 30, 40, 50, 61],
		data_dir: PathBuf::from("irrigation_data"),
	})
	.await?;

	let store = Store::new(bridge.data_dir());
	let state = store.load()?.unwrap_or_else(|| State::new(DEFAULT_ZONE_SECONDS));

	let (writes, mut written) = mpsc::unbounded_channel();
	let panel = Panel::new(&bridge, writes).await?;
	let (controller, effects) = Controller::boot(state, Timing::default(), Instant::now());
	let mut daemon = Daemon {
		controller,
		panel,
		store,
		shown: None,
	};
	daemon.perform(effects, false).await?;

	let mut serving = bridge.run();
	let mut terminate = signal(SignalKind::terminate())?;
	let mut interrupt = signal(SignalKind::interrupt())?;
	let mut leaving = false;

	loop {
		tokio::select! {
			// In this order: a report that is already waiting is heard before its deadline is declared missed.
			biased;
			served = &mut serving => return Ok(served?),
			() = async { tokio::select! { _ = terminate.recv() => (), _ = interrupt.recv() => () } } => {
				if leaving {
					// Not a clean exit, so whatever supervises us starts us again and the valve gets closed.
					return Err("asked to stop twice: leaving while the valve may still be open".into());
				}
				info!("asked to stop, closing the valve first");
				leaving = true;
				daemon.happened(Input::Stop).await?;
			},
			Some(write) = written.recv() => daemon.wrote(write).await?,
			() = until(daemon.controller.deadline()) => daemon.happened(Input::Timer).await?,
		}

		// HomeKit keeps being served until the Aqua has reported closed and the distributor has moved on.
		if leaving && daemon.controller.settled() {
			tokio::time::sleep(LINGER).await;
			info!("nothing in flight, goodbye");
			return Ok(());
		}
	}
}

async fn until(deadline: Option<Instant>) {
	match deadline {
		Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
		None => future::pending().await,
	}
}

/// The controller plus the hands it lacks: HomeKit and the disk.
struct Daemon {
	controller: Controller,
	panel: Panel,
	store: Store,
	/// What Home was last told.
	shown: Option<View>,
}

impl Daemon {
	/// HomeKit wrote something.
	async fn wrote(&mut self, write: Write) -> Result<()> {
		tokio::time::sleep(SETTLE).await;

		// The plumbing is between us and the hub. Everything else is something Home shows, so whatever HomeKit
		// made of it is shown again as it really is.
		let touched = !matches!(write, Write::Feedback(_) | Write::Plumbing(..));
		if let Write::Plumbing(plumbing @ (Plumbing::Sync | Plumbing::Stop), on) = write {
			warn!("{plumbing:?} was pressed by something else");
			if on {
				self.panel.release(plumbing);
			}
		}

		let input = asked(write, &self.controller.view());
		if input.is_none() && touched {
			info!("{write:?} from HomeKit is not something we do, putting it back");
		}
		let effects = input.map_or_else(Vec::new, |input| self.controller.handle(Instant::now(), input));
		self.perform(effects, touched).await
	}

	async fn happened(&mut self, input: Input) -> Result<()> {
		let effects = self.controller.handle(Instant::now(), input);
		self.perform(effects, false).await
	}

	async fn perform(&mut self, mut effects: Vec<Effect>, touched: bool) -> Result<()> {
		// The controller never answers a failed save with another save, so this goes round twice at most.
		while !self.apply(effects).await? {
			effects = self.controller.handle(Instant::now(), Input::PersistFailed);
		}

		let view = self.controller.view();
		self.panel.show(&view, self.shown.as_ref(), touched).await?;
		self.shown = Some(view);
		Ok(())
	}

	/// Do the effects in order. Stops and returns `false` at the first save that fails, so nothing that relied on
	/// it being on disk ever happens.
	async fn apply(&self, effects: Vec<Effect>) -> Result<bool> {
		for effect in effects {
			match effect {
				Effect::Persist(state) => {
					if let Err(error) = self.store.save(&state) {
						error!("cannot save the state: {error}");
						return Ok(false);
					}
				},
				Effect::Water(on) => self.panel.water(on).await?,
				Effect::Sync => self.panel.press(Plumbing::Sync),
				Effect::Stop => self.panel.press(Plumbing::Stop),
			}
		}
		Ok(true)
	}
}

/// What a write from HomeKit asks of the controller. `None` is something we do not act on.
fn asked(write: Write, view: &View) -> Option<Input> {
	match write {
		Write::Feedback(open) => Some(Input::Reported(open)),
		Write::Plumbing(Plumbing::Water, on) => Some(Input::Switched(on)),
		Write::Run(true) => Some(Input::Run),
		Write::Zone { zone, on: true } => Some(Input::Zone(zone)),
		Write::Reset(true) => Some(Input::Reset),
		Write::Duration { zone, seconds } => Some(Input::Duration { zone, seconds }),
		// One stop, wherever it is asked for: `Run Irrigation` off, a zone that is running or waiting switched off,
		// or the sprinkler as a whole, which other apps than Home can switch.
		Write::Run(false) | Write::Enabled(false) => Some(Input::Stop),
		Write::Zone { zone, on: false } if view.zones.get(zone).is_some_and(|shown| *shown != ZoneView::Off) => {
			Some(Input::Stop)
		},
		// A zone cannot be left out of its round, and the momentary switches are pressed by nobody but us.
		Write::Zone { .. }
		| Write::ZoneEnabled { .. }
		| Write::Enabled(true)
		| Write::Reset(false)
		| Write::Plumbing(Plumbing::Sync | Plumbing::Stop, _) => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		program::ZONES,
		state::{Position, State},
	};

	/// What Home shows while the controller is in whatever state `inputs` bring it to.
	fn view(inputs: &[Input]) -> View {
		let state = State {
			durations: [3600; ZONES],
			position: Position::Known(0),
			fault: None,
		};
		let now = Instant::now();
		let (mut controller, _) = Controller::boot(state, Timing::default(), now);
		for input in inputs {
			controller.handle(now, *input);
		}
		controller.view()
	}

	#[test]
	fn run_irrigation_on_starts_a_round_and_off_stops() {
		assert_eq!(asked(Write::Run(true), &view(&[])), Some(Input::Run));
		assert_eq!(asked(Write::Run(false), &view(&[])), Some(Input::Stop));
	}

	#[test]
	fn switching_a_zone_on_asks_for_that_zone_alone() {
		for zone in 0..ZONES {
			assert_eq!(asked(Write::Zone { zone, on: true }, &view(&[])), Some(Input::Zone(zone)));
		}
	}

	#[test]
	fn switching_off_a_zone_that_is_running_or_waiting_is_a_stop() {
		let off = |zone| Write::Zone { zone, on: false };

		let watering_zone_1 = view(&[Input::Run, Input::Reported(false), Input::Reported(true)]);
		assert_eq!(asked(off(0), &watering_zone_1), Some(Input::Stop));

		let on_the_way_to_zone_3 = view(&[Input::Zone(2), Input::Reported(false), Input::Reported(true)]);
		assert_eq!(asked(off(0), &on_the_way_to_zone_3), Some(Input::Stop), "the burst in flight");
		assert_eq!(asked(off(2), &on_the_way_to_zone_3), Some(Input::Stop), "the zone that waits");
	}

	#[test]
	fn switching_off_a_zone_that_is_off_asks_for_nothing() {
		let watering_zone_1 = view(&[Input::Run, Input::Reported(false), Input::Reported(true)]);
		for zone in 1..ZONES {
			assert_eq!(asked(Write::Zone { zone, on: false }, &watering_zone_1), None);
		}
		assert_eq!(asked(Write::Zone { zone: ZONES, on: false }, &watering_zone_1), None, "no such zone");
	}

	#[test]
	fn what_home_offers_but_we_have_no_use_for_asks_for_nothing() {
		let idle = view(&[]);
		let unused = [
			Write::ZoneEnabled { zone: 0, on: false },
			Write::Enabled(true),
			Write::Reset(false),
			Write::Plumbing(Plumbing::Sync, true),
			Write::Plumbing(Plumbing::Stop, true),
		];
		for write in unused {
			assert_eq!(asked(write, &idle), None, "{write:?}");
		}
	}
}
