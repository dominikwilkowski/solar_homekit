//! The Aqua as we know it: what we asked of it and what it told us. Two facts, never merged.

use crate::controller::Effect;

/// What the Aqua last told us through `Water Feedback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reported {
	/// Nothing heard since the daemon started.
	#[default]
	Unknown,
	Open,
	Closed,
}

#[derive(Debug, Default)]
pub struct Valve {
	/// What the `Water` switch says. A Home automation relays every change of it to the Aqua.
	requested: bool,
	reported: Reported,
}

impl Valve {
	/// Ask the Aqua to open.
	pub fn open(&mut self) -> Effect {
		self.requested = true;
		Effect::Water(true)
	}

	/// Ask the Aqua to close. A switch that is already off cannot say "off" a second time, so then `Water Stop`
	/// says it instead.
	pub fn close(&mut self) -> Effect {
		if std::mem::take(&mut self.requested) {
			Effect::Water(false)
		} else {
			Effect::Stop
		}
	}

	/// Take our request back after the Aqua closed by itself. Asks for nothing new.
	pub fn release(&mut self) -> Option<Effect> {
		std::mem::take(&mut self.requested).then_some(Effect::Water(false))
	}

	/// The Aqua reported its state. Returns what it had reported before.
	pub fn report(&mut self, open: bool) -> Reported {
		std::mem::replace(&mut self.reported, if open { Reported::Open } else { Reported::Closed })
	}

	/// Somebody else flipped the `Water` switch.
	pub fn switched(&mut self, on: bool) {
		self.requested = on;
	}

	pub fn reported(&self) -> Reported {
		self.reported
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn close_uses_the_switch_only_while_it_is_on() {
		let mut valve = Valve::default();
		assert_eq!(valve.open(), Effect::Water(true));
		assert_eq!(valve.close(), Effect::Water(false));
		assert_eq!(valve.close(), Effect::Stop, "off cannot be repeated on the same switch");
	}

	#[test]
	fn release_asks_for_nothing_when_nothing_was_requested() {
		let mut valve = Valve::default();
		assert_eq!(valve.release(), None);
		valve.open();
		assert_eq!(valve.release(), Some(Effect::Water(false)));
		assert_eq!(valve.release(), None);
	}

	#[test]
	fn a_switch_flipped_by_someone_else_counts_as_requested() {
		let mut valve = Valve::default();
		valve.switched(true);
		assert_eq!(valve.close(), Effect::Water(false));
	}

	#[test]
	fn report_hands_back_the_previous_report() {
		let mut valve = Valve::default();
		assert_eq!(valve.report(true), Reported::Unknown);
		assert_eq!(valve.report(false), Reported::Open);
		assert_eq!(valve.reported(), Reported::Closed);
	}
}
