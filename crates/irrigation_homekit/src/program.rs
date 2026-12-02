//! What one press of Run turns into: a list of steps, each "water this zone for this long".
//!
//! The distributor only ever moves forward by one outlet, each time the water stops. So a full hour of watering
//! and a ten second burst that merely moves it on are the same step with a different length.

use std::{collections::VecDeque, time::Duration};

/// The outlets in use on the distributor. They fire in this order, and zone 1 is home.
pub const ZONES: usize = 4;

/// Where every program ends, and where an idle distributor is expected to stand.
pub const HOME: usize = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
	pub zone: usize,
	pub water: Duration,
}

/// The steps still to do. The first one is the step in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
	steps: VecDeque<Step>,
	wanted: bool,
}

impl Program {
	/// From wherever the distributor stands: bursts until it is home, then every zone for its own time.
	pub fn new(start: usize, durations: [Duration; ZONES], burst: Duration) -> Self {
		let homing = (start..ZONES).filter(|_| start != HOME).map(|zone| Step { zone, water: burst });
		let watering = durations.into_iter().enumerate().map(|(zone, water)| Step { zone, water });

		Program {
			steps: homing.chain(watering).collect(),
			wanted: true,
		}
	}

	/// The step in flight.
	pub fn current(&self) -> Option<Step> {
		self.steps.front().copied()
	}

	/// The step after the one in flight.
	pub fn following(&self) -> Option<Step> {
		self.steps.get(1).copied()
	}

	/// The step in flight is done. Returns the one that follows, if any.
	pub fn advance(&mut self) -> Option<Step> {
		self.steps.pop_front();
		self.current()
	}

	/// Stop watering but still go home: what is left shrinks to bursts, and ends at the last zone.
	pub fn cancel(&mut self, burst: Duration) {
		let home = self.steps.iter().position(|step| step.zone == ZONES - 1).map_or(self.steps.len(), |last| last + 1);
		self.steps.truncate(home);
		for step in &mut self.steps {
			step.water = step.water.min(burst);
		}
		self.wanted = false;
	}

	/// No more water at all: the step in flight ends now and nothing follows it.
	pub fn stop(&mut self) {
		self.steps.truncate(1);
		for step in &mut self.steps {
			step.water = Duration::ZERO;
		}
		self.wanted = false;
	}

	/// Whether the run is still wanted, as opposed to only finding its way home.
	pub fn wanted(&self) -> bool {
		self.wanted
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const BURST: Duration = Duration::from_secs(10);
	const HOUR: Duration = Duration::from_secs(3600);

	fn steps(mut program: Program) -> Vec<(usize, Duration)> {
		let mut steps = Vec::new();
		let mut current = program.current();
		while let Some(step) = current {
			steps.push((step.zone, step.water));
			current = program.advance();
		}
		steps
	}

	#[test]
	fn from_home_every_zone_gets_its_own_time() {
		let durations = [1, 2, 3, 4].map(Duration::from_secs);
		let program = Program::new(HOME, durations, BURST);
		assert_eq!(
			steps(program),
			[
				(0, durations[0]),
				(1, durations[1]),
				(2, durations[2]),
				(3, durations[3])
			]
		);
	}

	#[test]
	fn away_from_home_it_bursts_home_first() {
		let program = Program::new(2, [HOUR; ZONES], BURST);
		assert_eq!(steps(program), [(2, BURST), (3, BURST), (0, HOUR), (1, HOUR), (2, HOUR), (3, HOUR)]);
	}

	#[test]
	fn cancel_bursts_through_the_remaining_zones() {
		let mut program = Program::new(HOME, [HOUR; ZONES], BURST);
		program.advance();
		program.cancel(BURST);
		assert!(!program.wanted());
		assert_eq!(steps(program), [(1, BURST), (2, BURST), (3, BURST)]);
	}

	#[test]
	fn cancel_while_homing_does_not_go_round_again() {
		let mut program = Program::new(2, [HOUR; ZONES], BURST);
		program.cancel(BURST);
		assert_eq!(steps(program), [(2, BURST), (3, BURST)]);
	}

	#[test]
	fn cancel_never_lengthens_a_step() {
		let mut program = Program::new(HOME, [Duration::from_secs(5); ZONES], BURST);
		program.cancel(BURST);
		assert_eq!(program.current().unwrap().water, Duration::from_secs(5));
	}

	#[test]
	fn cancel_twice_changes_nothing() {
		let mut once = Program::new(HOME, [HOUR; ZONES], BURST);
		once.cancel(BURST);
		let mut twice = once.clone();
		twice.cancel(BURST);
		assert_eq!(once, twice);
	}

	#[test]
	fn stop_leaves_only_the_step_in_flight_with_no_water() {
		let mut program = Program::new(HOME, [HOUR; ZONES], BURST);
		program.advance();
		program.stop();
		assert_eq!(steps(program), [(1, Duration::ZERO)]);
	}
}
