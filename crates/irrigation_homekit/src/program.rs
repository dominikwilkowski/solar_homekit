//! What one press of Run, or one tap on a zone, turns into: a list of steps, each "water this zone for this long".
//!
//! The distributor only ever moves forward by one outlet, each time the water stops. So a full hour of watering
//! and a ten second burst that merely moves it on are the same step with a different length, and getting to a
//! zone means passing through every zone before it.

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

/// What a program was asked to water.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goal {
	/// Every zone.
	Round,
	/// This zone only.
	Zone(usize),
}

/// The steps still to do. The first one is the step in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
	steps: VecDeque<Step>,
	/// `None` once nothing is wanted any more and the steps left only bring the distributor home.
	goal: Option<Goal>,
}

impl Program {
	/// Every zone for its own time. From wherever the distributor stands: bursts until it is home first.
	pub fn round(start: usize, durations: [Duration; ZONES], burst: Duration) -> Self {
		let homing = (start..ZONES).filter(|_| start != HOME).map(|zone| Step { zone, water: burst });
		let watering = durations.into_iter().enumerate().map(|(zone, water)| Step { zone, water });

		Program {
			steps: homing.chain(watering).collect(),
			goal: Some(Goal::Round),
		}
	}

	/// One zone only. From wherever the distributor stands: bursts until it is there, the zone for its time, then
	/// bursts until it is home.
	pub fn single(start: usize, zone: usize, water: Duration, burst: Duration) -> Self {
		let burst = |zone| Step { zone, water: burst };
		let there = (start..).map(|passed| passed % ZONES).take_while(|passed| *passed != zone).map(burst);
		let home = (zone + 1..ZONES).map(burst);

		Program {
			steps: there.chain([Step { zone, water }]).chain(home).collect(),
			goal: Some(Goal::Zone(zone)),
		}
	}

	/// The zone a single-zone run is still on its way to.
	pub fn awaited(&self) -> Option<usize> {
		match self.goal {
			Some(Goal::Zone(zone)) if self.steps.iter().skip(1).any(|step| step.zone == zone) => Some(zone),
			_ => None,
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
		self.goal = None;
	}

	/// No more water at all: the step in flight ends now and nothing follows it.
	pub fn stop(&mut self) {
		self.steps.truncate(1);
		for step in &mut self.steps {
			step.water = Duration::ZERO;
		}
		self.goal = None;
	}

	/// Whether watering is still wanted, as opposed to only finding the way home.
	pub fn wanted(&self) -> bool {
		match self.goal {
			Some(Goal::Round) => true,
			Some(Goal::Zone(zone)) => self.steps.iter().any(|step| step.zone == zone),
			None => false,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const BURST: Duration = Duration::from_secs(10);
	const HOUR: Duration = Duration::from_secs(3600);

	type Walk = &'static [(usize, Duration)];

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
		let program = Program::round(HOME, durations, BURST);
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
		let program = Program::round(2, [HOUR; ZONES], BURST);
		assert_eq!(steps(program), [(2, BURST), (3, BURST), (0, HOUR), (1, HOUR), (2, HOUR), (3, HOUR)]);
	}

	#[test]
	fn cancel_bursts_through_the_remaining_zones() {
		let mut program = Program::round(HOME, [HOUR; ZONES], BURST);
		program.advance();
		program.cancel(BURST);
		assert!(!program.wanted());
		assert_eq!(steps(program), [(1, BURST), (2, BURST), (3, BURST)]);
	}

	#[test]
	fn cancel_while_homing_does_not_go_round_again() {
		let mut program = Program::round(2, [HOUR; ZONES], BURST);
		program.cancel(BURST);
		assert_eq!(steps(program), [(2, BURST), (3, BURST)]);
	}

	#[test]
	fn cancel_never_lengthens_a_step() {
		let mut program = Program::round(HOME, [Duration::from_secs(5); ZONES], BURST);
		program.cancel(BURST);
		assert_eq!(program.current().unwrap().water, Duration::from_secs(5));
	}

	#[test]
	fn cancel_twice_changes_nothing() {
		let mut once = Program::round(HOME, [HOUR; ZONES], BURST);
		once.cancel(BURST);
		let mut twice = once.clone();
		twice.cancel(BURST);
		assert_eq!(once, twice);
	}

	#[test]
	fn one_zone_is_walked_to_with_bursts_and_home_again_with_bursts() {
		// Where it starts, the zone asked for, and the zones it then waters with how much.
		let cases: [(usize, usize, Walk); 7] = [
			(HOME, 0, &[(0, HOUR), (1, BURST), (2, BURST), (3, BURST)]),
			(HOME, 1, &[(0, BURST), (1, HOUR), (2, BURST), (3, BURST)]),
			(HOME, 2, &[(0, BURST), (1, BURST), (2, HOUR), (3, BURST)]),
			(HOME, 3, &[(0, BURST), (1, BURST), (2, BURST), (3, HOUR)]),
			(2, 2, &[(2, HOUR), (3, BURST)]),
			(1, 3, &[(1, BURST), (2, BURST), (3, HOUR)]),
			(2, 1, &[(2, BURST), (3, BURST), (0, BURST), (1, HOUR), (2, BURST), (3, BURST)]),
		];

		for (start, zone, expected) in cases {
			let program = Program::single(start, zone, HOUR, BURST);
			assert_eq!(steps(program), expected, "from zone {} to zone {}", start + 1, zone + 1);
		}
	}

	#[test]
	fn the_one_zone_is_awaited_until_its_turn_and_wanted_until_it_is_done() {
		let mut program = Program::single(HOME, 2, HOUR, BURST);
		let mut seen = Vec::new();
		while let Some(step) = program.current() {
			seen.push((step.zone, program.awaited(), program.wanted()));
			program.advance();
		}
		assert_eq!(
			seen,
			[
				(0, Some(2), true),
				(1, Some(2), true),
				(2, None, true),
				(3, None, false)
			]
		);
	}

	#[test]
	fn a_full_round_awaits_no_zone_in_particular() {
		assert_eq!(Program::round(HOME, [HOUR; ZONES], BURST).awaited(), None);
	}

	#[test]
	fn cancel_on_the_way_to_one_zone_makes_all_of_it_bursts() {
		let mut program = Program::single(HOME, 2, HOUR, BURST);
		program.cancel(BURST);
		assert!(!program.wanted());
		assert_eq!(program.awaited(), None);
		assert_eq!(steps(program), [(0, BURST), (1, BURST), (2, BURST), (3, BURST)]);
	}

	#[test]
	fn stop_leaves_only_the_step_in_flight_with_no_water() {
		let mut program = Program::round(HOME, [HOUR; ZONES], BURST);
		program.advance();
		program.stop();
		assert_eq!(steps(program), [(1, Duration::ZERO)]);
	}
}
