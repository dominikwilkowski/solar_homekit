//! The HomeKit face of the daemon: the accessories, what HomeKit wrote to them, and how we write back.

use std::{
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use hap::{
	HapType,
	accessory::{contact_sensor::ContactSensorAccessory, switch::SwitchAccessory},
	characteristic::CharacteristicCallbacks,
	serde_json::Value,
};
use log::error;
use shared::{Accessory, Bridge, Result, information};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
	controller::{View, ZoneView},
	program::ZONES,
	sprinkler::SprinklerAccessory,
};

/// How long a momentary switch stays on before it springs back.
const PULSE: Duration = Duration::from_secs(1);

// Accessory ids. Part of the pairing: never reorder or reuse. The bridge itself is 1.
const RUN: u64 = 2;
const SPRINKLER: u64 = 3;
const FAULT: u64 = 4;
const RESET: u64 = 5;
const WATER: u64 = 6;
const FEEDBACK: u64 = 7;
const SYNC: u64 = 8;
const STOP: u64 = 9;

/// Something HomeKit wrote to one of our accessories. Our own writes never show up here.
///
/// Every write is accepted, also the ones we will not act on: hap-rs can only refuse a write by calling it a
/// communication failure, and HomeKit answers that by reconnecting and trying again, forty times in two seconds.
/// What we do not act on is simply shown the way it was again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
	/// `Run Irrigation` was switched.
	Run(bool),
	/// The sprinkler as a whole was switched. Home has no control for this, other apps do.
	Enabled(bool),
	/// A zone was switched on its own.
	Zone { zone: usize, on: bool },
	/// A zone's "Enable Zone" setting was switched.
	ZoneEnabled { zone: usize, on: bool },
	/// A zone's duration was changed.
	Duration { zone: usize, seconds: u32 },
	/// `Reset Irrigation Position` was switched.
	Reset(bool),
	/// The Aqua's state, relayed by the home hub. Every one of these is news.
	Feedback(bool),
	/// Somebody other than us touched a plumbing switch.
	Plumbing(Plumbing, bool),
}

/// The switches that exist only to be relayed to the Aqua by a Home automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plumbing {
	/// Stateful: on asks the Aqua to open, off asks it to close.
	Water,
	/// Momentary: asks the hub to read the Aqua and report it.
	Sync,
	/// Momentary: asks the Aqua to close, no matter what `Water` says.
	Stop,
}

/// Raised while one of our own writes is in flight.
type Ours = Arc<AtomicBool>;

/// One accessory on the bridge that can tell its own writes from HomeKit's.
///
/// hap-rs calls `on_update` for every write, ours included. HomeKit's writes and ours both hold the
/// accessory's lock, so a flag raised only under that lock tells them apart without a race.
#[derive(Clone)]
struct Handle {
	accessory: Accessory,
	ours: Ours,
}

impl Handle {
	/// Set a characteristic on the `nth` service of a type, without our own callback seeing it.
	async fn set(&self, service: HapType, nth: usize, characteristic: HapType, value: impl Into<Value>) -> Result<()> {
		let mut accessory = self.accessory.lock().await;
		let target = accessory
			.get_mut_services()
			.into_iter()
			.filter(|candidate| candidate.get_type() == service)
			.nth(nth)
			.ok_or_else(|| format!("missing {service:?} service {nth}"))?
			.get_mut_characteristic(characteristic)
			.ok_or_else(|| format!("missing {characteristic:?} characteristic"))?;

		let _raised = Raised::new(&self.ours);
		Ok(target.set_value(value.into()).await?)
	}
}

/// Lowers the flag again even if the write is cancelled half way.
struct Raised<'a>(&'a AtomicBool);

impl<'a> Raised<'a> {
	fn new(flag: &'a AtomicBool) -> Self {
		flag.store(true, Ordering::SeqCst);
		Raised(flag)
	}
}

impl Drop for Raised<'_> {
	fn drop(&mut self) {
		self.0.store(false, Ordering::SeqCst);
	}
}

/// Make a callback that passes HomeKit's writes on and lets our own through unseen.
fn external<T>(
	ours: &Ours,
	writes: &UnboundedSender<Write>,
	to_write: impl Fn(&T) -> Write + Send + Sync + 'static,
) -> impl FnMut(&T, &T) -> Result<()> + Send + Sync + 'static {
	let ours = ours.clone();
	let writes = writes.clone();
	move |_old, new| {
		// Sending never waits, and a daemon that is shutting down no longer listens. Neither is HomeKit's problem.
		if !ours.load(Ordering::SeqCst) && writes.send(to_write(new)).is_err() {
			error!("a write from HomeKit was dropped: nobody is listening");
		}
		Ok(())
	}
}

/// Every accessory of the irrigation bridge.
#[derive(Clone)]
pub struct Panel {
	run: Handle,
	sprinkler: Handle,
	fault: Handle,
	reset: Handle,
	water: Handle,
	sync: Handle,
	stop: Handle,
	/// When each zone's watering ends, for the countdown Home asks for.
	deadlines: Arc<Mutex<[Option<Instant>; ZONES]>>,
}

impl Panel {
	/// Build the accessories and put them on the bridge. HomeKit's writes arrive on `writes`.
	pub async fn new(bridge: &Bridge, writes: UnboundedSender<Write>) -> Result<Self> {
		let deadlines = Arc::new(Mutex::new([None; ZONES]));

		let run = Self::switch(bridge, RUN, "Run Irrigation", &writes, Write::Run).await?;
		let sprinkler = Self::sprinkler(bridge, &writes, &deadlines).await?;
		let mut sensor =
			ContactSensorAccessory::new(FAULT, information("Irrigation Fault", "Irrigation fault", "IRRIGATION4"))?;
		// hap-rs adds every optional characteristic set to zero, and for `StatusActive` zero means "not working".
		sensor.contact_sensor.status_active = None;
		sensor.contact_sensor.status_fault = None;
		sensor.contact_sensor.status_low_battery = None;
		sensor.contact_sensor.status_tampered = None;
		let fault = Handle {
			accessory: bridge.add(sensor).await?,
			ours: Ours::default(),
		};
		let reset = Self::switch(bridge, RESET, "Reset Irrigation Position", &writes, Write::Reset).await?;
		let water = Self::switch(bridge, WATER, "Water", &writes, |on| Write::Plumbing(Plumbing::Water, on)).await?;
		// The one switch we never write ourselves, so every write to it comes from the hub.
		Self::switch(bridge, FEEDBACK, "Water Feedback", &writes, Write::Feedback).await?;
		let sync = Self::switch(bridge, SYNC, "Water Sync", &writes, |on| Write::Plumbing(Plumbing::Sync, on)).await?;
		let stop = Self::switch(bridge, STOP, "Water Stop", &writes, |on| Write::Plumbing(Plumbing::Stop, on)).await?;

		Ok(Panel {
			run,
			sprinkler,
			fault,
			reset,
			water,
			sync,
			stop,
			deadlines,
		})
	}

	async fn switch(
		bridge: &Bridge,
		id: u64,
		name: &str,
		writes: &UnboundedSender<Write>,
		to_write: impl Fn(bool) -> Write + Send + Sync + 'static,
	) -> Result<Handle> {
		let ours = Ours::default();
		let mut accessory = SwitchAccessory::new(id, information(name, "Irrigation switch", &format!("IRRIGATION{id}")))?;
		accessory.switch.power_state.on_update(Some(external(&ours, writes, move |on: &bool| to_write(*on))));

		Ok(Handle {
			accessory: bridge.add(accessory).await?,
			ours,
		})
	}

	async fn sprinkler(
		bridge: &Bridge,
		writes: &UnboundedSender<Write>,
		deadlines: &Arc<Mutex<[Option<Instant>; ZONES]>>,
	) -> Result<Handle> {
		let ours = Ours::default();
		let mut accessory =
			SprinklerAccessory::new(SPRINKLER, information("Irrigation", "Irrigation sprinkler", "IRRIGATION3"), ZONES)
				.await?;

		accessory.system.active.on_update(Some(external(&ours, writes, |active: &u8| Write::Enabled(*active == 1))));

		for (zone, valve) in accessory.zones.iter_mut().enumerate() {
			valve.active.on_update(Some(external(&ours, writes, move |active: &u8| Write::Zone { zone, on: *active == 1 })));
			if let Some(is_configured) = valve.is_configured.as_mut() {
				is_configured.on_update(Some(external(&ours, writes, move |configured: &u8| Write::ZoneEnabled {
					zone,
					on: *configured == 1,
				})));
			}
			if let Some(set_duration) = valve.set_duration.as_mut() {
				set_duration.on_update(Some(external(&ours, writes, move |seconds: &u32| Write::Duration {
					zone,
					seconds: *seconds,
				})));
			}

			// Computed when Home asks, so the countdown is right whenever Home is opened and nothing has to tick.
			if let Some(remaining_duration) = valve.remaining_duration.as_mut() {
				let deadlines = deadlines.clone();
				remaining_duration.on_read(Some(move || {
					let until = deadlines.lock().expect("deadlines lock poisoned")[zone];
					Ok(Some(until.map_or(0, remaining_seconds)))
				}));
			}
		}

		Ok(Handle {
			accessory: bridge.add(accessory).await?,
			ours,
		})
	}

	/// Make Home show `view`. Only what differs from `shown` is written, plus, when HomeKit has just `touched`
	/// something, everything it is able to change: that is what makes a tap we did not act on spring back.
	pub async fn show(&self, view: &View, shown: Option<&View>, touched: bool) -> Result<()> {
		let differs = |changed: fn(&View, &View) -> bool| shown.is_none_or(|shown| changed(shown, view));

		if touched || differs(|shown, view| shown.run != view.run) {
			self.run.set(HapType::Switch, 0, HapType::PowerState, view.run).await?;
		}
		if touched || differs(|shown, view| shown.reset != view.reset) {
			self.reset.set(HapType::Switch, 0, HapType::PowerState, view.reset).await?;
		}
		if differs(|shown, view| shown.busy != view.busy) {
			self.sprinkler.set(HapType::IrrigationSystem, 0, HapType::InUse, u8::from(view.busy)).await?;
		}
		// Open is what notifies, so this one is never written twice.
		if differs(|shown, view| shown.fault != view.fault) {
			self.fault.set(HapType::ContactSensor, 0, HapType::ContactSensorState, u8::from(view.fault)).await?;
			self.sprinkler.set(HapType::IrrigationSystem, 0, HapType::StatusFault, u8::from(view.fault)).await?;
		}
		if touched || shown.is_none() {
			// Switches HomeKit offers that we have no use for. They always read "on".
			self.sprinkler.set(HapType::IrrigationSystem, 0, HapType::Active, 1u8).await?;
			for zone in 0..ZONES {
				self.sprinkler.set(HapType::Valve, zone, HapType::IsConfigured, 1u8).await?;
			}
		}
		for zone in 0..ZONES {
			if touched || shown.is_none_or(|shown| shown.durations[zone] != view.durations[zone]) {
				self.sprinkler.set(HapType::Valve, zone, HapType::SetDuration, view.durations[zone]).await?;
			}
			if touched || shown.is_none_or(|shown| shown.zones[zone] != view.zones[zone]) {
				self.zone(zone, view.zones[zone]).await?;
			}
		}
		Ok(())
	}

	/// Ask the Aqua to open or close.
	pub async fn water(&self, on: bool) -> Result<()> {
		self.water.set(HapType::Switch, 0, HapType::PowerState, on).await
	}

	/// Press a momentary plumbing switch: on now, off a moment later, so the next press is an edge again.
	pub fn press(&self, plumbing: Plumbing) {
		let Some(handle) = self.momentary(plumbing) else {
			return;
		};
		tokio::spawn(async move {
			let pressed = handle.set(HapType::Switch, 0, HapType::PowerState, true).await;
			tokio::time::sleep(PULSE).await;
			let released = handle.set(HapType::Switch, 0, HapType::PowerState, false).await;
			if let Err(error) = pressed.and(released) {
				error!("failed to press {plumbing:?}: {error}");
			}
		});
	}

	/// Let a momentary plumbing switch spring back after somebody else pressed it.
	pub fn release(&self, plumbing: Plumbing) {
		let Some(handle) = self.momentary(plumbing) else {
			return;
		};
		tokio::spawn(async move {
			tokio::time::sleep(PULSE).await;
			if let Err(error) = handle.set(HapType::Switch, 0, HapType::PowerState, false).await {
				error!("failed to release {plumbing:?}: {error}");
			}
		});
	}

	/// `Water` is the only plumbing switch that keeps its state.
	fn momentary(&self, plumbing: Plumbing) -> Option<Handle> {
		match plumbing {
			Plumbing::Water => None,
			Plumbing::Sync => Some(self.sync.clone()),
			Plumbing::Stop => Some(self.stop.clone()),
		}
	}

	async fn zone(&self, zone: usize, view: ZoneView) -> Result<()> {
		// `Active` is what was asked for, `InUse` is what the Aqua reported.
		let (active, in_use, until) = match view {
			ZoneView::Off => (0u8, 0u8, None),
			ZoneView::Requested => (1, 0, None),
			ZoneView::Running { until } => (1, 1, Some(until)),
			ZoneView::Stopping => (0, 1, None),
		};
		self.deadlines.lock().expect("deadlines lock poisoned")[zone] = until;

		// The countdown goes first: Home reads it the moment the zone comes into use.
		self.sprinkler.set(HapType::Valve, zone, HapType::RemainingDuration, until.map_or(0, remaining_seconds)).await?;
		self.sprinkler.set(HapType::Valve, zone, HapType::Active, active).await?;
		self.sprinkler.set(HapType::Valve, zone, HapType::InUse, in_use).await
	}
}

fn remaining_seconds(until: Instant) -> u32 {
	until.saturating_duration_since(Instant::now()).as_secs() as u32
}
