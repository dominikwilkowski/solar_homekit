//! What one press of Run, or one tap on a zone, turns into: a list of steps, each "water this zone for this long".
//!
//! The distributor only ever moves forward by one outlet, each time the water stops. So a full hour of watering
//! and a ten second burst that merely moves it on are the same step with a different length, and getting to a
//! zone means passing through every zone before it.

use std::{collections::VecDeque, time::Duration};

/// The outlets in use on the distributor. They fire in this order, round and round.
pub const ZONES: usize = 4;

/// The zone a human puts the distributor on before a Reset.
pub const FIRST: usize = 0;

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
	/// `None` once it has been stopped.
	goal: Option<Goal>,
}

impl Program {
	/// Every zone for its own time, beginning with the one the distributor stands on. Where a round begins does not
	/// matter, and after a full one the distributor stands where it stood before.
	pub fn round(start: usize, durations: [Duration; ZONES]) -> Self {
		let zones = (start..start + ZONES).map(|zone| zone % ZONES);

		Program {
			steps: zones
				.map(|zone| Step {
					zone,
					water: durations[zone],
				})
				.collect(),
			goal: Some(Goal::Round),
		}
	}

	/// One zone only. From wherever the distributor stands: bursts until it is there, then the zone for its time.
	pub fn single(start: usize, zone: usize, water: Duration, burst: Duration) -> Self {
		let there = (start..).map(|passed| passed % ZONES).take_while(|passed| *passed != zone);
		let bursts = there.map(|zone| Step { zone, water: burst });

		Program {
			steps: bursts.chain([Step { zone, water }]).collect(),
			goal: Some(Goal::Zone(zone)),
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

	/// No more water: the step in flight ends now and nothing follows it.
	pub fn stop(&mut self) {
		self.steps.truncate(1);
		for step in &mut self.steps {
			step.water = Duration::ZERO;
		}
		self.goal = None;
	}

	/// Whether this is a round of every zone that has not been stopped.
	pub fn full(&self) -> bool {
		self.goal == Some(Goal::Round)
	}

	/// The zone a single-zone run is still on its way to.
	pub fn awaited(&self) -> Option<usize> {
		match self.goal {
			Some(Goal::Zone(zone)) if self.current().is_some_and(|step| step.zone != zone) => Some(zone),
			_ => None,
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
	fn a_round_waters_every_zone_for_its_own_time() {
		let durations = [1, 2, 3, 4].map(Duration::from_secs);
		assert_eq!(
			steps(Program::round(FIRST, durations)),
			[
				(0, durations[0]),
				(1, durations[1]),
				(2, durations[2]),
				(3, durations[3])
			]
		);
	}

	#[test]
	fn a_round_starts_where_the_distributor_stands() {
		let durations = [1, 2, 3, 4].map(Duration::from_secs);
		assert_eq!(
			steps(Program::round(2, durations)),
			[
				(2, durations[2]),
				(3, durations[3]),
				(0, durations[0]),
				(1, durations[1])
			]
		);
	}

	#[test]
	fn one_zone_is_walked_to_with_bursts_and_nothing_follows_it() {
		// Where it starts, the zone asked for, and the zones it then waters with how much.
		let cases: [(usize, usize, Walk); 7] = [
			(FIRST, 0, &[(0, HOUR)]),
			(FIRST, 1, &[(0, BURST), (1, HOUR)]),
			(FIRST, 2, &[(0, BURST), (1, BURST), (2, HOUR)]),
			(FIRST, 3, &[(0, BURST), (1, BURST), (2, BURST), (3, HOUR)]),
			(2, 2, &[(2, HOUR)]),
			(1, 3, &[(1, BURST), (2, BURST), (3, HOUR)]),
			(2, 1, &[(2, BURST), (3, BURST), (0, BURST), (1, HOUR)]),
		];

		for (start, zone, expected) in cases {
			let program = Program::single(start, zone, HOUR, BURST);
			assert_eq!(steps(program), expected, "from zone {} to zone {}", start + 1, zone + 1);
		}
	}

	#[test]
	fn the_one_zone_is_awaited_until_its_turn() {
		let mut program = Program::single(FIRST, 2, HOUR, BURST);
		let mut seen = Vec::new();
		while let Some(step) = program.current() {
			seen.push((step.zone, program.awaited()));
			program.advance();
		}
		assert_eq!(seen, [(0, Some(2)), (1, Some(2)), (2, None)]);
	}

	#[test]
	fn only_a_round_is_a_full_run() {
		let round = Program::round(FIRST, [HOUR; ZONES]);
		assert!(round.full());
		assert_eq!(round.awaited(), None);

		assert!(!Program::single(FIRST, 2, HOUR, BURST).full());
	}

	#[test]
	fn stop_leaves_only_the_step_in_flight_with_no_water() {
		let mut program = Program::round(FIRST, [HOUR; ZONES]);
		program.advance();
		program.stop();
		assert_eq!(steps(program), [(1, Duration::ZERO)]);
	}

	#[test]
	fn after_a_stop_nothing_is_wanted_any_more() {
		for mut program in [
			Program::round(FIRST, [HOUR; ZONES]),
			Program::single(FIRST, 2, HOUR, BURST),
		] {
			program.stop();
			assert!(!program.full());
			assert_eq!(program.awaited(), None);
		}
	}
}
