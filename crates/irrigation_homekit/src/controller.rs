//! The brain. It is told one thing that happened, changes its mind, and answers with what to do about it.
//!
//! It touches nothing itself: no clock, no disk, no HomeKit. That is what makes every rule in here testable.
//!
//! Four rules run through all of it:
//! 1. We keep the clock, HomeKit only relays.
//! 2. Only what the Aqua reports is believed. Asking is not knowing.
//! 3. Where the distributor stands is remembered. A run begins there, and a stop simply leaves it there.
//! 4. Never water blind. Position unknown or valve not answering: stop and wait for a human.

use std::time::{Duration, Instant};

use log::{error, info, warn};

use crate::{
	program::{FIRST, Program, Step, ZONES},
	state::{Fault, Position, State, ZONE_SECONDS},
	valve::{Reported, Valve},
};

/// How long to wait for things.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
	/// How long the Aqua, or the hub for a sync, gets to answer.
	pub confirm: Duration,
	/// How long the water stays off after every closure, so the distributor can move on.
	pub cooldown: Duration,
	/// The short watering that only moves the distributor on.
	pub burst: Duration,
	/// How often the hub is asked before a run or a reset gives up. It can take over a minute to listen again
	/// after the daemon restarts.
	pub sync_attempts: u32,
}

impl Default for Timing {
	fn default() -> Self {
		Timing {
			confirm: Duration::from_secs(30),
			cooldown: Duration::from_secs(30),
			burst: Duration::from_secs(*ZONE_SECONDS.start() as u64),
			sync_attempts: 4,
		}
	}
}

/// One thing that happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
	/// `Run Irrigation` was switched on: water every zone.
	Run,
	/// A zone was switched on by itself: water only that one.
	Zone(usize),
	/// Close now and ask for no more water. The distributor is left where that puts it.
	Stop,
	/// A zone's time was changed in Home.
	Duration { zone: usize, seconds: u32 },
	/// "I have put the distributor on zone 1."
	Reset,
	/// The Aqua reported open or closed.
	Reported(bool),
	/// Somebody else flipped the `Water` switch.
	Switched(bool),
	/// The moment given by [`Controller::deadline`] has come.
	Timer,
	/// The last `Persist` did not make it to disk. Nothing after it in that batch was done.
	PersistFailed,
}

/// One thing to do. They are done in order, and a `Persist` that fails stops everything after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
	/// Save this state.
	Persist(State),
	/// Flip the `Water` switch, which asks the Aqua to open or close.
	Water(bool),
	/// Press `Water Sync`: the hub answers with a report of the Aqua's state.
	Sync,
	/// Press `Water Stop`: the Aqua is told to close whatever `Water` says.
	Stop,
}

/// What one zone shows in Home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneView {
	Off,
	/// Asked to open, not reported open yet.
	Requested,
	/// Reported open. Home counts down to `until`.
	Running {
		until: Instant,
	},
	/// Asked to close, not reported closed yet.
	Stopping,
}

/// Everything Home shows, worked out from scratch every time. If HomeKit changes any of it, it is simply shown
/// again: that is how a tap we do not act on springs back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
	/// `Run Irrigation`: a round of every zone is in flight.
	pub run: bool,
	/// Any run is in flight, down to the pause after its last zone.
	pub busy: bool,
	pub fault: bool,
	/// `Reset Irrigation Position`: a reset is being checked.
	pub reset: bool,
	pub zones: [ZoneView; ZONES],
	pub durations: [u32; ZONES],
}

/// What is being done.
#[derive(Debug)]
enum Job {
	/// Walking through a program's steps.
	Run(Program),
	/// A human says the distributor is on zone 1. Believed once the valve is closed and has stayed closed.
	Reset,
	/// The position is lost. Make sure the valve is closed, then wait for a human.
	Recover,
}

/// What is being waited for. One step of a program goes Opening, Watering, Closing, Cooldown.
#[derive(Debug, Clone, Copy)]
enum Phase {
	/// For the hub to say whether the Aqua is open or closed.
	Syncing { attempt: u32, deadline: Instant },
	/// For the Aqua to report open.
	Opening { deadline: Instant },
	/// For the step's time to pass. Counted from the report, not from the request.
	Watering { opened: Instant },
	/// For the Aqua to report closed.
	Closing { deadline: Instant },
	/// For the distributor to move on.
	Cooldown { until: Instant },
}

#[derive(Debug)]
struct Task {
	job: Job,
	phase: Phase,
}

pub struct Controller {
	timing: Timing,
	/// What is on disk, or about to be.
	state: State,
	valve: Valve,
	/// `None` is idle.
	task: Option<Task>,
}

impl Controller {
	/// Start from what was on disk. Nothing is ever resumed: a daemon that died mid-run only makes sure the valve
	/// is closed.
	pub fn boot(state: State, timing: Timing, now: Instant) -> (Self, Vec<Effect>) {
		let mut effects = Vec::new();
		let mut controller = Controller {
			timing,
			state,
			valve: Valve::default(),
			task: None,
		};

		// Left behind by a version that still had a home zone.
		if controller.state.fault == Some(Fault::AwayFromHome) {
			controller.state.fault = None;
		}
		if state.position == Position::Unknown {
			controller.state.fault.get_or_insert(Fault::Interrupted);
			controller.task = Some(controller.sync(now, Job::Recover, 1, &mut effects));
		}
		match controller.state.fault {
			Some(fault) => warn!("starting at {:?} with a fault: {fault}", state.position),
			None => info!("starting at {:?}, all well", state.position),
		}

		(controller, effects)
	}

	pub fn handle(&mut self, now: Instant, input: Input) -> Vec<Effect> {
		let mut effects = Vec::new();
		match input {
			Input::Run => self.run(now, None, &mut effects),
			Input::Zone(zone) => self.run(now, Some(zone), &mut effects),
			Input::Stop => self.stop(now, &mut effects),
			Input::Duration { zone, seconds } => self.duration(zone, seconds, &mut effects),
			Input::Reset => self.reset(now, &mut effects),
			Input::Reported(open) => self.reported(now, open, &mut effects),
			Input::Switched(on) => {
				warn!("the Water switch was turned {} by something else", if on { "on" } else { "off" });
				self.valve.switched(on);
			},
			Input::Timer => self.timer(now, &mut effects),
			Input::PersistFailed => {
				error!("fault: {}", Fault::PersistFailed);
				self.state.fault = Some(Fault::PersistFailed);
				self.stop(now, &mut effects);
				// The disk has just refused us. Winding down must not depend on asking it again.
				effects.retain(|effect| !matches!(effect, Effect::Persist(_)));
			},
		}
		effects
	}

	/// When to send [`Input::Timer`].
	pub fn deadline(&self) -> Option<Instant> {
		let task = self.task.as_ref()?;
		Some(match task.phase {
			Phase::Syncing { deadline, .. } | Phase::Opening { deadline } | Phase::Closing { deadline } => deadline,
			Phase::Watering { opened } => opened + task.job.step().map_or(Duration::ZERO, |step| step.water),
			Phase::Cooldown { until } => until,
		})
	}

	/// Whether a run is in flight.
	pub fn busy(&self) -> bool {
		matches!(self.task, Some(Task { job: Job::Run(_), .. }))
	}

	/// Whether the daemon may exit without leaving an open valve behind that nobody is watching.
	pub fn settled(&self) -> bool {
		match &self.task {
			None => true,
			Some(Task { job: Job::Run(_), .. }) => false,
			Some(Task {
				job: Job::Reset | Job::Recover,
				..
			}) => self.valve.reported() != Reported::Open,
		}
	}

	pub fn view(&self) -> View {
		let mut view = View {
			run: false,
			busy: self.busy(),
			fault: self.state.fault.is_some(),
			reset: false,
			zones: [ZoneView::Off; ZONES],
			durations: self.state.durations,
		};

		match &self.task {
			Some(Task {
				job: Job::Run(program),
				phase,
			}) => {
				view.run = program.full();
				// A tapped zone waits from the tap until the distributor has been walked to it.
				if let Some(zone) = program.awaited() {
					view.zones[zone] = ZoneView::Requested;
				}
				if let Some(step) = program.current() {
					view.zones[step.zone] = match *phase {
						Phase::Syncing { .. } | Phase::Opening { .. } => ZoneView::Requested,
						Phase::Watering { opened } => ZoneView::Running {
							until: opened + step.water,
						},
						Phase::Closing { .. } if self.valve.reported() == Reported::Open => ZoneView::Stopping,
						Phase::Closing { .. } | Phase::Cooldown { .. } => ZoneView::Off,
					};
				}
				// A run is stopped by switching off a zone, so while the water is off between two steps the zone
				// that is next already shows as waiting.
				if let (Phase::Cooldown { .. }, Some(next)) = (phase, program.following()) {
					view.zones[next.zone] = ZoneView::Requested;
				}
			},
			Some(Task { job: Job::Reset, .. }) => view.reset = true,
			_ => {},
		}
		view
	}

	/// Start a run: every zone, or `only` one of them.
	fn run(&mut self, now: Instant, only: Option<usize>, effects: &mut Vec<Effect>) {
		if self.task.is_some() {
			info!("Run ignored: something is still in flight");
			return;
		}
		let Position::Known(start) = self.state.position else {
			warn!("Run refused: the position is unknown. Put the distributor on zone 1, then press Reset.");
			return;
		};

		// The times are copied here, so a change made in Home during the run waits for the next one.
		let durations = self.state.durations.map(|seconds| Duration::from_secs(seconds.into()));
		let program = match only {
			None => Program::round(start, durations),
			Some(zone) => match durations.get(zone) {
				Some(water) => Program::single(start, zone, *water, self.timing.burst),
				None => {
					warn!("Run refused: there is no zone {}", zone + 1);
					return;
				},
			},
		};

		// Saved before anything else. From here until the run is over, a daemon that dies must wake up knowing
		// that it does not know where the distributor is.
		self.state.position = Position::Unknown;
		self.state.fault = None;
		effects.push(Effect::Persist(self.state));

		match only {
			Some(zone) => info!("run of zone {} only accepted, starting at zone {}", zone + 1, start + 1),
			None => info!("run accepted, starting at zone {}", start + 1),
		}
		self.task = Some(self.sync(now, Job::Run(program), 1, effects));
	}

	fn stop(&mut self, now: Instant, effects: &mut Vec<Effect>) {
		self.task = match self.task.take() {
			Some(Task {
				job: Job::Run(program),
				phase: Phase::Syncing { .. },
			}) => {
				info!("stopped before any water was asked for");
				self.unstarted(&program, effects);
				None
			},
			Some(Task {
				job: Job::Run(mut program),
				phase,
			}) => {
				info!("stopped");
				program.stop();
				let phase = match phase {
					Phase::Opening { .. } | Phase::Watering { .. } => self.close(now, effects),
					settling => settling,
				};
				Some(Task {
					job: Job::Run(program),
					phase,
				})
			},
			Some(Task { job: Job::Reset, .. }) => {
				info!("reset abandoned");
				None
			},
			// Making sure the valve is closed is not something to stop.
			other => other,
		};
	}

	fn duration(&mut self, zone: usize, seconds: u32, effects: &mut Vec<Effect>) {
		if zone >= ZONES || !ZONE_SECONDS.contains(&seconds) {
			warn!("zone {} time of {seconds}s ignored: outside {ZONE_SECONDS:?}", zone + 1);
			return;
		}
		if self.state.durations[zone] != seconds {
			info!("zone {} now waters for {seconds}s", zone + 1);
			self.state.durations[zone] = seconds;
			effects.push(Effect::Persist(self.state));
		}
	}

	fn reset(&mut self, now: Instant, effects: &mut Vec<Effect>) {
		if self.task.is_some() {
			info!("Reset ignored: something is still in flight");
			return;
		}
		info!("reset asked for, checking that the valve is closed and stays closed");
		self.task = Some(self.sync(now, Job::Reset, 1, effects));
	}

	fn reported(&mut self, now: Instant, open: bool, effects: &mut Vec<Effect>) {
		let was_open = self.valve.report(open) == Reported::Open;
		info!("the Aqua reports {}", if open { "open" } else { "closed" });

		let Some(Task { mut job, phase }) = self.task.take() else {
			if open {
				self.lost(Fault::UnexpectedOpen, effects);
			}
			return;
		};

		self.task = match (phase, open) {
			(Phase::Syncing { .. }, false) => match job {
				Job::Run(program) => Some(self.open(now, program, effects)),
				Job::Reset => Some(Task {
					job,
					phase: self.cooldown(now),
				}),
				Job::Recover => {
					info!("the valve is closed. Waiting for a human.");
					None
				},
			},
			(Phase::Syncing { .. }, true) => match job {
				Job::Recover => Some(Task {
					job,
					phase: self.close(now, effects),
				}),
				// Somebody is using the water. Leave it to them.
				Job::Run(_) | Job::Reset => {
					self.lost(Fault::UnexpectedOpen, effects);
					None
				},
			},
			(Phase::Opening { .. }, true) => Some(Task {
				job,
				phase: Phase::Watering { opened: now },
			}),
			(Phase::Watering { .. }, false) => {
				// Closed, so the distributor moves on and we still know where to. That was the run.
				self.raise(Fault::UnexpectedClose);
				if let Job::Run(program) = &mut job {
					program.stop();
				}
				effects.extend(self.valve.release());
				Some(Task {
					job,
					phase: self.cooldown(now),
				})
			},
			// A closed report only counts for a valve that was seen open. Otherwise it may never have opened, and
			// then the distributor never moved.
			(Phase::Closing { .. }, false) if was_open => match job {
				Job::Recover => {
					info!("the valve is closed. Waiting for a human.");
					None
				},
				Job::Run(_) | Job::Reset => Some(Task {
					job,
					phase: self.cooldown(now),
				}),
			},
			(Phase::Cooldown { .. }, true) => {
				self.lost(Fault::UnexpectedOpen, effects);
				None
			},
			// Late, repeated or simply not what is being waited for.
			(phase, _) => Some(Task { job, phase }),
		};
	}

	fn timer(&mut self, now: Instant, effects: &mut Vec<Effect>) {
		if self.deadline().is_none_or(|deadline| now < deadline) {
			return;
		}
		let Some(Task { job, phase }) = self.task.take() else {
			return;
		};

		self.task = match phase {
			Phase::Syncing { attempt, .. } => match job {
				Job::Run(program) if attempt >= self.timing.sync_attempts => {
					self.raise(Fault::SyncFailed);
					self.unstarted(&program, effects);
					None
				},
				Job::Reset if attempt >= self.timing.sync_attempts => {
					warn!("reset failed: the home hub did not answer");
					None
				},
				// Recovery never gives up: the valve may be open.
				job => Some(self.sync(now, job, attempt + 1, effects)),
			},
			Phase::Opening { .. } => Some(self.unanswered(now, Fault::OpenNotConfirmed, effects)),
			Phase::Watering { .. } => Some(Task {
				job,
				phase: self.close(now, effects),
			}),
			Phase::Closing { .. } => match job {
				Job::Recover => Some(self.sync(now, job, 1, effects)),
				Job::Run(_) | Job::Reset => Some(self.unanswered(now, Fault::CloseNotConfirmed, effects)),
			},
			Phase::Cooldown { .. } => match job {
				Job::Run(mut program) => {
					let next = program.current().map_or(FIRST, |done| (done.zone + 1) % ZONES);
					if program.advance().is_some() {
						Some(self.open(now, program, effects))
					} else {
						self.rest(next, effects);
						None
					}
				},
				Job::Reset => {
					info!("reset accepted: the distributor is taken to be on zone 1");
					self.state.fault = None;
					self.rest(FIRST, effects);
					None
				},
				Job::Recover => None,
			},
		};
	}

	/// Ask the hub what the Aqua is doing. Its answer also proves the hub is listening to us.
	fn sync(&self, now: Instant, job: Job, attempt: u32, effects: &mut Vec<Effect>) -> Task {
		effects.push(Effect::Sync);
		Task {
			job,
			phase: Phase::Syncing {
				attempt,
				deadline: now + self.timing.confirm,
			},
		}
	}

	/// Begin the program's current step.
	fn open(&mut self, now: Instant, program: Program, effects: &mut Vec<Effect>) -> Task {
		if let Some(step) = program.current() {
			info!("zone {}: asking for water for {}s", step.zone + 1, step.water.as_secs());
		}
		effects.push(self.valve.open());
		Task {
			job: Job::Run(program),
			phase: Phase::Opening {
				deadline: now + self.timing.confirm,
			},
		}
	}

	fn close(&mut self, now: Instant, effects: &mut Vec<Effect>) -> Phase {
		effects.push(self.valve.close());
		Phase::Closing {
			deadline: now + self.timing.confirm,
		}
	}

	fn cooldown(&self, now: Instant) -> Phase {
		Phase::Cooldown {
			until: now + self.timing.cooldown,
		}
	}

	/// The valve did not answer. The position is lost with it, but an open valve is not walked away from: ask it
	/// to close once more, then keep asking the hub until it is known to be closed.
	fn unanswered(&mut self, now: Instant, fault: Fault, effects: &mut Vec<Effect>) -> Task {
		effects.push(self.valve.close());
		self.lost(fault, effects);
		self.sync(now, Job::Recover, 1, effects)
	}

	/// A run that never asked for water leaves the distributor where it was going to start.
	fn unstarted(&mut self, program: &Program, effects: &mut Vec<Effect>) {
		match program.current() {
			Some(step) => self.rest(step.zone, effects),
			None => self.lost(Fault::Interrupted, effects),
		}
	}

	/// Come to rest on a known zone. The next run begins there.
	fn rest(&mut self, zone: usize, effects: &mut Vec<Effect>) {
		self.state.position = Position::Known(zone);
		info!("at rest on zone {}", zone + 1);
		effects.push(Effect::Persist(self.state));
	}

	/// The position can no longer be trusted. Only a human can fix that.
	fn lost(&mut self, fault: Fault, effects: &mut Vec<Effect>) {
		let before = self.state;
		self.raise(fault);
		self.state.position = Position::Unknown;
		if self.state != before {
			effects.push(Effect::Persist(self.state));
		}
	}

	fn raise(&mut self, fault: Fault) {
		if self.state.fault != Some(fault) {
			warn!("fault: {fault}");
		}
		self.state.fault = Some(fault);
	}
}

impl Job {
	fn step(&self) -> Option<Step> {
		match self {
			Job::Run(program) => program.current(),
			Job::Reset | Job::Recover => None,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const HOUR: Duration = Duration::from_secs(3600);
	const CONFIRM: Duration = Duration::from_secs(30);
	const COOLDOWN: Duration = Duration::from_secs(30);
	const BURST: Duration = Duration::from_secs(10);

	fn state(position: Position, fault: Option<Fault>) -> State {
		State {
			durations: [3600; ZONES],
			position,
			fault,
		}
	}

	fn saved(position: Position, fault: Option<Fault>) -> Effect {
		Effect::Persist(state(position, fault))
	}

	const ZONE_1: Position = Position::Known(FIRST);

	/// A way to get a controller into the phase a test is about.
	type Start = fn() -> Rig;

	/// What happens next, one after the other. `None` lets the deadline pass.
	type Script = &'static [Option<Input>];

	/// A controller with a clock that only moves when the test says so.
	struct Rig {
		controller: Controller,
		now: Instant,
	}

	impl Rig {
		fn boot(state: State) -> (Self, Vec<Effect>) {
			let now = Instant::now();
			let (controller, effects) = Controller::boot(state, Timing::default(), now);
			(Rig { controller, now }, effects)
		}

		/// Idle on zone 1 with nothing wrong.
		fn ready() -> Self {
			Self::at(ZONE_1, None)
		}

		/// Idle with the valve known to be closed.
		fn at(position: Position, fault: Option<Fault>) -> Self {
			let (mut rig, _) = Self::boot(state(position, fault));
			if position == Position::Unknown {
				rig.feed(Input::Reported(false));
			}
			assert!(rig.controller.task.is_none());
			rig
		}

		fn syncing() -> Self {
			let mut rig = Self::ready();
			rig.feed(Input::Run);
			rig
		}

		fn opening() -> Self {
			let mut rig = Self::syncing();
			rig.feed(Input::Reported(false));
			rig
		}

		fn watering() -> Self {
			let mut rig = Self::opening();
			rig.feed(Input::Reported(true));
			rig
		}

		fn closing() -> Self {
			let mut rig = Self::watering();
			rig.timer();
			rig
		}

		fn cooldown() -> Self {
			let mut rig = Self::closing();
			rig.feed(Input::Reported(false));
			rig
		}

		fn feed(&mut self, input: Input) -> Vec<Effect> {
			self.controller.handle(self.now, input)
		}

		fn pass(&mut self, time: Duration) {
			self.now += time;
		}

		/// Let the clock run to the deadline, then fire it.
		fn timer(&mut self) -> Vec<Effect> {
			self.now = self.controller.deadline().expect("nothing is being waited for");
			self.feed(Input::Timer)
		}

		/// Play an Aqua and a hub that do everything asked of them, until nothing is in flight.
		fn finish(&mut self) -> Vec<Effect> {
			let mut effects = Vec::new();
			while let Some(task) = &self.controller.task {
				effects.extend(match task.phase {
					Phase::Syncing { .. } | Phase::Closing { .. } => self.feed(Input::Reported(false)),
					Phase::Opening { .. } => self.feed(Input::Reported(true)),
					Phase::Watering { .. } | Phase::Cooldown { .. } => self.timer(),
				});
			}
			effects
		}

		fn idle(&self) -> bool {
			self.controller.task.is_none()
		}

		fn position(&self) -> Position {
			self.controller.state.position
		}

		fn fault(&self) -> Option<Fault> {
			self.controller.state.fault
		}

		/// The zone shown as anything but off, if any.
		fn zone(&self) -> Option<(usize, ZoneView)> {
			let zones = self.controller.view().zones;
			let mut shown = zones.into_iter().enumerate().filter(|(_, view)| *view != ZoneView::Off);
			let zone = shown.next();
			assert!(shown.next().is_none(), "more than one zone is shown");
			zone
		}
	}

	fn openings(effects: &[Effect]) -> usize {
		effects.iter().filter(|effect| **effect == Effect::Water(true)).count()
	}

	// A run that goes well

	#[test]
	fn a_run_waters_every_zone_in_turn_and_ends_where_it_started() {
		let mut rig = Rig::ready();
		let start = rig.now;

		assert_eq!(rig.feed(Input::Run), [saved(Position::Unknown, None), Effect::Sync]);
		assert_eq!(rig.feed(Input::Reported(false)), [Effect::Water(true)]);

		for zone in 0..ZONES {
			assert_eq!(rig.zone(), Some((zone, ZoneView::Requested)));
			assert_eq!(rig.feed(Input::Reported(true)), []);
			assert_eq!(rig.zone(), Some((zone, ZoneView::Running { until: rig.now + HOUR })));

			assert_eq!(rig.timer(), [Effect::Water(false)]);
			assert_eq!(rig.zone(), Some((zone, ZoneView::Stopping)));
			assert_eq!(rig.feed(Input::Reported(false)), []);
			let waiting = (zone + 1 < ZONES).then_some((zone + 1, ZoneView::Requested));
			assert_eq!(rig.zone(), waiting, "during the pause the zone that is next shows as waiting");

			let after_cooldown = rig.timer();
			if zone + 1 < ZONES {
				assert_eq!(after_cooldown, [Effect::Water(true)]);
			} else {
				assert_eq!(after_cooldown, [saved(ZONE_1, None)]);
			}
		}

		assert!(rig.idle());
		assert_eq!(rig.now - start, (HOUR + COOLDOWN) * ZONES as u32);
		let view = rig.controller.view();
		assert!(!view.run && !view.busy && !view.fault);
	}

	#[test]
	fn the_zone_time_is_counted_from_the_report_not_from_the_request() {
		let mut rig = Rig::opening();
		rig.pass(Duration::from_secs(16));
		rig.feed(Input::Reported(true));
		assert_eq!(rig.controller.deadline(), Some(rig.now + HOUR));
	}

	#[test]
	fn the_valve_and_the_hub_each_get_thirty_seconds_to_answer() {
		for rig in [Rig::syncing(), Rig::opening(), Rig::closing()] {
			assert_eq!(rig.controller.deadline(), Some(rig.now + CONFIRM));
		}
	}

	#[test]
	fn the_disk_says_unknown_before_the_hub_is_even_asked() {
		let mut rig = Rig::ready();
		let effects = rig.feed(Input::Run);
		assert_eq!(effects.first(), Some(&saved(Position::Unknown, None)));
		assert_eq!(openings(&rig.finish()), ZONES);
	}

	#[test]
	fn a_run_shows_as_wanted_and_busy_from_the_first_moment() {
		let rig = Rig::syncing();
		let view = rig.controller.view();
		assert!(view.run && view.busy);
		assert_eq!(rig.zone(), Some((0, ZoneView::Requested)));
	}

	/// A run is stopped by switching off a zone, so while more water is to come there is always one to switch off.
	#[test]
	fn while_more_water_is_to_come_a_zone_shows_as_waiting() {
		let mut rig = Rig::cooldown();
		assert_eq!(rig.zone(), Some((1, ZoneView::Requested)));

		rig.feed(Input::Stop);
		assert_eq!(rig.zone(), None, "nothing more is coming");
	}

	#[test]
	fn the_daemon_may_only_leave_when_no_valve_is_left_open_behind_it() {
		let late_open = || {
			let mut rig = Rig::opening();
			rig.timer();
			rig.feed(Input::Reported(true));
			rig
		};
		let will_not_close = || {
			let mut rig = Rig::closing();
			rig.timer();
			rig
		};
		let found_open_after_a_crash = || {
			let (mut rig, _) = Rig::boot(state(Position::Unknown, None));
			rig.feed(Input::Reported(true));
			rig
		};
		let unanswered_after_a_crash = || Rig::boot(state(Position::Unknown, None)).0;
		let reset = || {
			let mut rig = Rig::ready();
			rig.feed(Input::Reset);
			rig
		};

		let cases: [(&str, &dyn Fn() -> Rig, bool); 9] = [
			("idle", &Rig::ready, true),
			("syncing for a run", &Rig::syncing, false),
			("watering", &Rig::watering, false),
			("cooldown", &Rig::cooldown, false),
			("opened late after open was not confirmed", &late_open, false),
			("close was not confirmed", &will_not_close, false),
			("found open after a crash", &found_open_after_a_crash, false),
			("hub silent after a crash, valve never seen open", &unanswered_after_a_crash, true),
			("reset being checked", &reset, true),
		];

		for (name, rig, settled) in cases {
			let mut rig = rig();
			assert_eq!(rig.controller.settled(), settled, "{name}");

			rig.feed(Input::Stop);
			rig.finish();
			assert!(rig.controller.settled(), "{name}: settled once the valve has reported closed");
		}
	}

	#[test]
	fn a_valve_that_opens_after_it_was_given_up_on_is_closed() {
		let mut rig = Rig::opening();
		rig.timer();

		assert_eq!(rig.feed(Input::Reported(true)), [Effect::Stop], "Water is off already, so Water Stop says it");
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(rig.idle());
		assert_eq!(rig.position(), Position::Unknown);
	}

	#[test]
	fn a_valve_that_will_not_report_closed_is_asked_until_it_does() {
		let mut rig = Rig::closing();
		rig.timer();

		for _ in 0..5 {
			assert_eq!(rig.timer(), [Effect::Sync], "hub silent: ask again");
		}
		for _ in 0..5 {
			assert_eq!(rig.feed(Input::Reported(true)), [Effect::Stop], "still open: close it again");
			assert_eq!(rig.timer(), [Effect::Sync], "no closed report: start over");
		}
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(rig.idle());
	}

	#[test]
	fn a_timer_that_fires_early_changes_nothing() {
		let mut rig = Rig::watering();
		rig.pass(HOUR - Duration::from_secs(1));
		assert_eq!(rig.feed(Input::Timer), []);
		assert!(matches!(rig.zone(), Some((0, ZoneView::Running { .. }))));
	}

	#[test]
	fn a_new_run_clears_the_old_fault() {
		let mut rig = Rig::at(ZONE_1, Some(Fault::UnexpectedClose));
		assert!(rig.controller.view().fault);
		rig.feed(Input::Run);
		assert!(!rig.controller.view().fault);
	}

	// What goes wrong, phase by phase

	#[test]
	fn every_failure_ends_safely() {
		struct Case {
			name: &'static str,
			rig: fn() -> Rig,
			/// `None` lets the deadline pass.
			input: Option<Input>,
			effects: Vec<Effect>,
			fault: Option<Fault>,
			position: Position,
			idle: bool,
		}

		let lost = |fault| saved(Position::Unknown, Some(fault));
		let cases = [
			Case {
				name: "valve found open before a run: somebody is using the water, leave it alone",
				rig: Rig::syncing,
				input: Some(Input::Reported(true)),
				effects: vec![lost(Fault::UnexpectedOpen)],
				fault: Some(Fault::UnexpectedOpen),
				position: Position::Unknown,
				idle: true,
			},
			Case {
				name: "open not confirmed: take the request back, position lost, keep asking until it is closed",
				rig: Rig::opening,
				input: None,
				effects: vec![Effect::Water(false), lost(Fault::OpenNotConfirmed), Effect::Sync],
				fault: Some(Fault::OpenNotConfirmed),
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "a closed report while waiting for open is not an answer",
				rig: Rig::opening,
				input: Some(Input::Reported(false)),
				effects: vec![],
				fault: None,
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "closed while watering: take the request back, and that was the run",
				rig: Rig::watering,
				input: Some(Input::Reported(false)),
				effects: vec![Effect::Water(false)],
				fault: Some(Fault::UnexpectedClose),
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "a second open report while watering is ignored",
				rig: Rig::watering,
				input: Some(Input::Reported(true)),
				effects: vec![],
				fault: None,
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "close not confirmed: say it again through Water Stop, position lost, keep asking until it is closed",
				rig: Rig::closing,
				input: None,
				effects: vec![Effect::Stop, lost(Fault::CloseNotConfirmed), Effect::Sync],
				fault: Some(Fault::CloseNotConfirmed),
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "a late open report while closing is ignored",
				rig: Rig::closing,
				input: Some(Input::Reported(true)),
				effects: vec![],
				fault: None,
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "opened during the cooldown: leave it alone, position lost",
				rig: Rig::cooldown,
				input: Some(Input::Reported(true)),
				effects: vec![lost(Fault::UnexpectedOpen)],
				fault: Some(Fault::UnexpectedOpen),
				position: Position::Unknown,
				idle: true,
			},
			Case {
				name: "a second closed report during the cooldown is ignored",
				rig: Rig::cooldown,
				input: Some(Input::Reported(false)),
				effects: vec![],
				fault: None,
				position: Position::Unknown,
				idle: false,
			},
			Case {
				name: "opened while idle: leave it alone, position lost",
				rig: Rig::ready,
				input: Some(Input::Reported(true)),
				effects: vec![lost(Fault::UnexpectedOpen)],
				fault: Some(Fault::UnexpectedOpen),
				position: Position::Unknown,
				idle: true,
			},
			Case {
				name: "a closed report while idle means nothing",
				rig: Rig::ready,
				input: Some(Input::Reported(false)),
				effects: vec![],
				fault: None,
				position: ZONE_1,
				idle: true,
			},
		];

		for case in cases {
			let mut rig = (case.rig)();
			let effects = match case.input {
				Some(input) => rig.feed(input),
				None => rig.timer(),
			};
			assert_eq!(effects, case.effects, "{}: effects", case.name);
			assert_eq!(rig.fault(), case.fault, "{}: fault", case.name);
			assert_eq!(rig.position(), case.position, "{}: position", case.name);
			assert_eq!(rig.idle(), case.idle, "{}: idle", case.name);
			assert_eq!(rig.controller.view().fault, case.fault.is_some(), "{}: sensor", case.name);
		}
	}

	#[test]
	fn a_hub_that_does_not_answer_is_asked_again_then_the_run_is_dropped() {
		let mut rig = Rig::syncing();
		for _ in 1..Timing::default().sync_attempts {
			assert_eq!(rig.timer(), [Effect::Sync]);
		}

		// No water was asked for, so the distributor has not moved.
		assert_eq!(rig.timer(), [saved(ZONE_1, Some(Fault::SyncFailed))]);
		assert!(rig.idle());
	}

	#[test]
	fn after_an_unexpected_close_no_more_water_is_asked_for_and_the_fault_stays() {
		let mut rig = Rig::watering();
		rig.pass(Duration::from_secs(600));
		rig.feed(Input::Reported(false));
		let view = rig.controller.view();
		assert!(!view.run, "the run is over");
		assert!(view.busy, "but the distributor is still moving on");

		let before = rig.now;
		assert_eq!(
			rig.finish(),
			[saved(Position::Known(1), Some(Fault::UnexpectedClose))],
			"it closed, so the distributor moved on by one"
		);
		assert_eq!(rig.now - before, COOLDOWN);
	}

	#[test]
	fn an_unexpected_open_is_saved_once() {
		let mut rig = Rig::ready();
		assert_eq!(rig.feed(Input::Reported(true)).len(), 1);
		rig.feed(Input::Reported(false));
		assert_eq!(rig.feed(Input::Reported(true)), []);
	}

	// One zone on its own

	/// The steps a tap on zone 3 turns into while the distributor stands on zone 1.
	const TO_ZONE_3: [(usize, Duration); 3] = [(0, BURST), (1, BURST), (2, HOUR)];

	#[test]
	fn a_tapped_zone_is_walked_to_with_bursts_and_watered_for_its_time() {
		let mut rig = Rig::ready();
		let start = rig.now;

		assert_eq!(rig.feed(Input::Zone(2)), [saved(Position::Unknown, None), Effect::Sync]);
		assert_eq!(rig.feed(Input::Reported(false)), [Effect::Water(true)]);

		for (index, (zone, water)) in TO_ZONE_3.into_iter().enumerate() {
			assert_eq!(rig.feed(Input::Reported(true)), []);
			assert_eq!(rig.controller.view().zones[zone], ZoneView::Running { until: rig.now + water });
			assert_eq!(rig.timer(), [Effect::Water(false)]);
			assert_eq!(rig.feed(Input::Reported(false)), []);

			let after_cooldown = rig.timer();
			if index + 1 < TO_ZONE_3.len() {
				assert_eq!(after_cooldown, [Effect::Water(true)]);
			} else {
				assert_eq!(after_cooldown, [saved(Position::Known(3), None)], "it rests on the zone after");
			}
		}

		assert!(rig.idle());
		assert_eq!(rig.now - start, HOUR + BURST * 2 + COOLDOWN * 3);
	}

	#[test]
	fn a_tapped_zone_shows_as_waiting_until_its_turn() {
		use ZoneView::{Off, Requested};

		let mut rig = Rig::ready();
		rig.feed(Input::Zone(2));
		let view = rig.controller.view();
		assert_eq!(view.zones, [Requested, Off, Requested, Off], "the first burst and the tapped zone both wait");
		assert!(!view.run && view.busy, "Run Irrigation is the full round, and stays off");

		rig.feed(Input::Reported(false));
		rig.feed(Input::Reported(true));
		assert!(matches!(rig.controller.view().zones, [ZoneView::Running { .. }, Off, Requested, Off]));

		// Through zones 1 and 2, up to zone 3 reporting open.
		for _ in 0..2 {
			rig.timer();
			rig.feed(Input::Reported(false));
			rig.timer();
			rig.feed(Input::Reported(true));
		}
		assert_eq!(rig.zone(), Some((2, ZoneView::Running { until: rig.now + HOUR })));

		rig.timer();
		rig.feed(Input::Reported(false));
		assert_eq!(rig.zone(), None, "nothing follows the tapped zone");
	}

	#[test]
	fn a_tapped_zone_waters_for_its_own_time() {
		let mut rig = Rig::ready();
		rig.feed(Input::Duration { zone: 1, seconds: 600 });
		rig.feed(Input::Zone(1));
		rig.feed(Input::Reported(false));

		let start = rig.now;
		rig.finish();
		assert_eq!(rig.now - start, Duration::from_secs(600) + BURST + COOLDOWN * 2);
		assert_eq!(rig.position(), Position::Known(2));
	}

	#[test]
	fn a_tapped_zone_is_reached_from_wherever_the_distributor_stands() {
		let (mut rig, _) = Rig::boot(state(Position::Known(2), None));

		assert_eq!(rig.feed(Input::Zone(1)), [saved(Position::Unknown, None), Effect::Sync]);
		let effects = rig.finish();
		assert_eq!(openings(&effects), 4, "bursts on zones 3, 4 and 1, then zone 2 itself");
		assert_eq!(effects.last(), Some(&saved(Position::Known(2), None)));
	}

	#[test]
	fn a_zone_tap_that_cannot_be_acted_on_does_nothing_and_springs_back() {
		let reset = || {
			let mut rig = Rig::ready();
			rig.feed(Input::Reset);
			rig
		};
		let cases: [(&str, &dyn Fn() -> Rig, usize); 4] = [
			("the position is unknown", &|| Rig::at(Position::Unknown, Some(Fault::CloseNotConfirmed)), 2),
			("a run is in flight", &Rig::watering, 2),
			("a reset is being checked", &reset, 2),
			("there is no such zone", &Rig::ready, ZONES),
		];

		for (name, rig, zone) in cases {
			let mut rig = rig();
			let before = rig.controller.view();
			assert_eq!(rig.feed(Input::Zone(zone)), [], "{name}: effects");
			assert_eq!(rig.controller.view(), before, "{name}: what Home shows");
		}
	}

	#[test]
	fn stopping_on_the_way_to_a_tapped_zone_asks_for_no_more_water() {
		let mut rig = Rig::ready();
		rig.feed(Input::Zone(2));
		rig.feed(Input::Reported(false));
		rig.feed(Input::Reported(true));

		assert_eq!(rig.feed(Input::Stop), [Effect::Water(false)]);
		assert_eq!(rig.controller.view().zones[2], ZoneView::Off, "the tapped zone no longer waits");

		let effects = rig.finish();
		assert_eq!(openings(&effects), 0);
		assert_eq!(effects.last(), Some(&saved(Position::Known(1), None)));
	}

	#[test]
	fn switching_a_tapped_zone_off_again_just_ends_it() {
		let mut rig = Rig::ready();
		rig.feed(Input::Zone(0));
		rig.feed(Input::Reported(false));
		rig.feed(Input::Reported(true));
		rig.pass(Duration::from_secs(600));

		assert_eq!(rig.feed(Input::Stop), [Effect::Water(false)]);
		assert_eq!(rig.finish(), [saved(Position::Known(1), None)], "one zone further, and nothing wrong");
		assert!(!rig.controller.view().fault);
	}

	// Stop: no more water

	#[test]
	fn stop_before_any_water_was_asked_for_ends_at_once() {
		let mut rig = Rig::syncing();
		assert_eq!(rig.feed(Input::Stop), [saved(ZONE_1, None)]);
		assert!(rig.idle());
	}

	#[test]
	fn stop_closes_at_once_and_asks_for_no_more_water() {
		let cases: [(&str, Start, Vec<Effect>); 4] = [
			("opening", Rig::opening, vec![Effect::Water(false)]),
			("watering", Rig::watering, vec![Effect::Water(false)]),
			("closing", Rig::closing, vec![]),
			("cooldown", Rig::cooldown, vec![]),
		];

		for (name, rig, at_once) in cases {
			let mut rig = rig();
			assert_eq!(rig.feed(Input::Stop), at_once, "{name}: at once");
			assert!(!rig.controller.view().run, "{name}: Run is shown off");

			if name == "opening" {
				// The valve was already on its way: it opens after all, then closes.
				rig.feed(Input::Reported(true));
			}
			let effects = rig.finish();
			assert_eq!(openings(&effects), 0, "{name}: no more water");
			assert_eq!(
				effects.last(),
				Some(&saved(Position::Known(1), None)),
				"{name}: the zone was watered, so the distributor moved on one, and nothing is wrong"
			);
		}
	}

	#[test]
	fn a_stop_while_opening_does_not_take_a_closed_report_for_a_valve_never_seen_open() {
		let mut rig = Rig::opening();
		rig.feed(Input::Stop);

		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(!rig.idle(), "still waiting: the valve may never have opened");

		assert_eq!(
			rig.timer(),
			[
				Effect::Stop,
				saved(Position::Unknown, Some(Fault::CloseNotConfirmed)),
				Effect::Sync
			]
		);
		assert!(!rig.controller.busy());
	}

	#[test]
	fn a_run_starts_where_the_distributor_stands() {
		let (mut rig, effects) = Rig::boot(state(Position::Known(2), None));
		assert_eq!(effects, []);

		assert_eq!(rig.feed(Input::Run), [saved(Position::Unknown, None), Effect::Sync]);
		rig.feed(Input::Reported(false));

		let start = rig.now;
		for zone in [2, 3, 0, 1] {
			assert_eq!(rig.zone(), Some((zone, ZoneView::Requested)));
			rig.feed(Input::Reported(true));
			assert_eq!(rig.zone(), Some((zone, ZoneView::Running { until: rig.now + HOUR })));
			rig.timer();
			rig.feed(Input::Reported(false));
			rig.timer();
		}

		assert!(rig.idle());
		assert_eq!(rig.now - start, (HOUR + COOLDOWN) * ZONES as u32, "no time spent getting anywhere first");
		assert_eq!(rig.position(), Position::Known(2), "after a full round it stands where it started");
		assert_eq!(rig.fault(), None);
	}

	// What is not allowed

	#[test]
	fn a_run_is_refused_while_the_position_is_unknown() {
		let mut rig = Rig::at(Position::Unknown, Some(Fault::CloseNotConfirmed));
		assert_eq!(rig.feed(Input::Run), []);
		assert!(rig.idle());
		assert!(!rig.controller.view().run, "the switch springs back");
	}

	#[test]
	fn a_run_is_ignored_until_a_stop_has_settled() {
		let mut rig = Rig::watering();
		rig.feed(Input::Stop);

		assert_eq!(rig.feed(Input::Run), []);
		assert!(!rig.controller.view().run, "the switch springs back");
		assert_eq!(openings(&rig.finish()), 0, "still only settling");

		assert_eq!(openings(&[rig.feed(Input::Run), rig.finish()].concat()), ZONES, "and then it runs");
	}

	#[test]
	fn a_stop_while_idle_does_nothing() {
		let mut rig = Rig::ready();
		assert_eq!(rig.feed(Input::Stop), []);
		assert_eq!(rig.position(), ZONE_1);
	}

	// Saving fails

	#[test]
	fn a_run_that_cannot_be_saved_never_asks_for_water() {
		let mut rig = Rig::ready();
		// The daemon stops at the failed `Persist`, so the `Sync` after it never happens.
		rig.feed(Input::Run);

		assert_eq!(rig.feed(Input::PersistFailed), []);
		assert!(rig.idle());
		assert_eq!(rig.position(), ZONE_1, "nothing moved");
		assert_eq!(rig.fault(), Some(Fault::PersistFailed));
		assert_eq!(rig.controller.deadline(), None);
	}

	#[test]
	fn a_failed_save_during_a_zone_closes_the_valve_and_does_not_retry_in_a_loop() {
		let mut rig = Rig::watering();
		rig.feed(Input::Duration { zone: 3, seconds: 600 });

		assert_eq!(rig.feed(Input::PersistFailed), [Effect::Water(false)]);
		let effects = rig.finish();
		assert_eq!(openings(&effects), 0);
		assert_eq!(
			effects,
			[saved_with(
				[3600, 3600, 3600, 600],
				Position::Known(1),
				Fault::PersistFailed
			)]
		);

		// That last save fails as well: nothing more is tried.
		assert_eq!(rig.feed(Input::PersistFailed), []);
		assert!(rig.idle());
	}

	fn saved_with(durations: [u32; ZONES], position: Position, fault: Fault) -> Effect {
		Effect::Persist(State {
			durations,
			position,
			fault: Some(fault),
		})
	}

	// Zone times

	#[test]
	fn a_zone_time_is_saved_and_shown() {
		let mut rig = Rig::ready();
		let effects = rig.feed(Input::Duration { zone: 1, seconds: 1800 });
		assert_eq!(
			effects,
			[Effect::Persist(State {
				durations: [3600, 1800, 3600, 3600],
				position: ZONE_1,
				fault: None,
			})]
		);
		assert_eq!(rig.controller.view().durations, [3600, 1800, 3600, 3600]);
		assert_eq!(rig.feed(Input::Duration { zone: 1, seconds: 1800 }), [], "nothing changed, nothing saved");
	}

	#[test]
	fn a_zone_time_out_of_range_is_ignored_and_springs_back() {
		for (zone, seconds) in [(0, 0), (0, 9), (0, 3601), (4, 600)] {
			let mut rig = Rig::ready();
			assert_eq!(rig.feed(Input::Duration { zone, seconds }), []);
			assert_eq!(rig.controller.view().durations, [3600; ZONES]);
		}
	}

	#[test]
	fn a_zone_time_changed_during_a_run_waits_for_the_next_run() {
		let mut rig = Rig::watering();
		rig.feed(Input::Duration { zone: 0, seconds: 600 });
		rig.feed(Input::Duration { zone: 1, seconds: 600 });
		assert_eq!(rig.controller.deadline(), Some(rig.now + HOUR));

		let start = rig.now;
		rig.finish();
		assert_eq!(rig.now - start, (HOUR + COOLDOWN) * ZONES as u32);

		rig.feed(Input::Run);
		rig.feed(Input::Reported(false));
		let start = rig.now;
		rig.finish();
		assert_eq!(rig.now - start, (Duration::from_secs(600) + COOLDOWN) * 2 + (HOUR + COOLDOWN) * 2);
	}

	// Reset: a human says the distributor is on zone 1

	#[test]
	fn reset_is_believed_once_the_valve_is_closed_and_has_stayed_closed() {
		let mut rig = Rig::at(Position::Unknown, Some(Fault::CloseNotConfirmed));

		assert_eq!(rig.feed(Input::Reset), [Effect::Sync]);
		assert!(rig.controller.view().reset);
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert_eq!(rig.controller.deadline(), Some(rig.now + COOLDOWN));

		assert_eq!(rig.timer(), [saved(ZONE_1, None)]);
		let view = rig.controller.view();
		assert!(!view.reset && !view.fault);

		assert_eq!(openings(&[rig.feed(Input::Run), rig.finish()].concat()), ZONES);
	}

	#[test]
	fn reset_fails_safely() {
		let stuck = Some(Fault::CloseNotConfirmed);
		let cases: [(&str, Script, Option<Fault>); 3] = [
			("the valve is open", &[Some(Input::Reported(true))], Some(Fault::UnexpectedOpen)),
			(
				"the valve opens before the cooldown is over",
				&[Some(Input::Reported(false)), Some(Input::Reported(true))],
				Some(Fault::UnexpectedOpen),
			),
			("the hub never answers", &[None, None, None, None], stuck),
		];

		for (name, inputs, fault) in cases {
			let mut rig = Rig::at(Position::Unknown, stuck);
			rig.feed(Input::Reset);
			for input in inputs {
				match input {
					Some(input) => rig.feed(*input),
					None => rig.timer(),
				};
			}
			assert!(rig.idle(), "{name}: idle");
			assert_eq!(rig.position(), Position::Unknown, "{name}: position");
			assert_eq!(rig.fault(), fault, "{name}: fault");
			assert!(!rig.controller.view().reset, "{name}: the switch springs back");
		}
	}

	#[test]
	fn reset_is_ignored_while_something_is_in_flight() {
		let mut rig = Rig::watering();
		assert_eq!(rig.feed(Input::Reset), []);
		assert!(!rig.controller.view().reset);
		assert!(matches!(rig.zone(), Some((0, ZoneView::Running { .. }))));
	}

	#[test]
	fn a_run_is_ignored_while_a_reset_is_being_checked() {
		let mut rig = Rig::ready();
		rig.feed(Input::Reset);
		assert_eq!(rig.feed(Input::Run), []);
		assert!(!rig.controller.busy());
		assert!(rig.controller.view().reset, "the reset goes on");
		assert_eq!(rig.finish(), [saved(ZONE_1, None)]);
	}

	// Starting up

	#[test]
	fn starting_up_never_resumes_anything() {
		struct Case {
			name: &'static str,
			on_disk: State,
			effects: Vec<Effect>,
			fault: Option<Fault>,
		}

		let cases = [
			Case {
				name: "position known, all well: touch nothing",
				on_disk: state(ZONE_1, None),
				effects: vec![],
				fault: None,
			},
			Case {
				name: "position known with an old fault: it is still shown",
				on_disk: state(ZONE_1, Some(Fault::UnexpectedClose)),
				effects: vec![],
				fault: Some(Fault::UnexpectedClose),
			},
			Case {
				name: "somewhere in the round: touch nothing, the next run starts there",
				on_disk: state(Position::Known(2), None),
				effects: vec![],
				fault: None,
			},
			Case {
				name: "a fault from when zone 1 was home is dropped",
				on_disk: state(Position::Known(2), Some(Fault::AwayFromHome)),
				effects: vec![],
				fault: None,
			},
			Case {
				name: "died mid-run: find out whether the valve is open",
				on_disk: state(Position::Unknown, None),
				effects: vec![Effect::Sync],
				fault: Some(Fault::Interrupted),
			},
			Case {
				name: "position lost before the restart: the reason is kept",
				on_disk: state(Position::Unknown, Some(Fault::OpenNotConfirmed)),
				effects: vec![Effect::Sync],
				fault: Some(Fault::OpenNotConfirmed),
			},
			Case {
				name: "fresh install",
				on_disk: State::new(3600),
				effects: vec![Effect::Sync],
				fault: Some(Fault::Unaligned),
			},
		];

		for case in cases {
			let (rig, effects) = Rig::boot(case.on_disk);
			assert_eq!(effects, case.effects, "{}: effects", case.name);
			assert_eq!(rig.fault(), case.fault, "{}: fault", case.name);
			assert_eq!(rig.position(), case.on_disk.position, "{}: position", case.name);
			assert!(!rig.controller.busy(), "{}: no run", case.name);
			assert_eq!(rig.zone(), None, "{}: no zone", case.name);
		}
	}

	#[test]
	fn after_a_crash_an_open_valve_is_closed_and_nothing_else_happens() {
		let (mut rig, _) = Rig::boot(state(Position::Unknown, None));

		assert_eq!(rig.feed(Input::Reported(true)), [Effect::Stop]);
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(rig.idle());
		assert_eq!(rig.position(), Position::Unknown);
		assert_eq!(rig.fault(), Some(Fault::Interrupted));
	}

	#[test]
	fn after_a_crash_a_closed_valve_is_left_alone() {
		let (mut rig, _) = Rig::boot(state(Position::Unknown, None));
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(rig.idle());
	}

	#[test]
	fn after_a_crash_the_hub_is_asked_until_it_answers() {
		let (mut rig, _) = Rig::boot(state(Position::Unknown, None));
		for _ in 0..20 {
			assert_eq!(rig.timer(), [Effect::Sync]);
		}
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert!(rig.idle());
	}

	#[test]
	fn after_a_crash_a_valve_that_will_not_close_is_asked_again() {
		let (mut rig, _) = Rig::boot(state(Position::Unknown, None));
		rig.feed(Input::Reported(true));

		assert_eq!(rig.timer(), [Effect::Sync], "no closed report: start over");
		assert_eq!(rig.feed(Input::Reported(true)), [Effect::Stop]);
	}

	#[test]
	fn a_stop_does_not_interrupt_making_sure_the_valve_is_closed() {
		let (mut rig, _) = Rig::boot(state(Position::Unknown, None));
		assert_eq!(rig.feed(Input::Stop), []);
		assert!(!rig.idle());
		assert!(!rig.controller.busy(), "but it does not keep the daemon from shutting down");
	}

	// The Water switch in somebody else's hands

	#[test]
	fn a_water_switch_turned_off_by_hand_makes_the_close_go_through_water_stop() {
		let mut rig = Rig::watering();
		rig.feed(Input::Switched(false));
		assert_eq!(rig.timer(), [Effect::Stop], "the switch is already off and cannot say it again");
	}

	#[test]
	fn a_valve_that_closed_by_itself_gets_no_second_off_when_the_switch_is_already_off() {
		let mut rig = Rig::watering();
		rig.feed(Input::Switched(false));
		assert_eq!(rig.feed(Input::Reported(false)), []);
		assert_eq!(rig.fault(), Some(Fault::UnexpectedClose));
	}
}
