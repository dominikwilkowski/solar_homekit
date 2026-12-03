//! What survives a restart: the zone times, where the distributor stands, and what went wrong last.

use std::{
	fmt,
	fs::{self, File},
	io::{ErrorKind, Write},
	ops::RangeInclusive,
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use shared::Result;

use crate::program::ZONES;

/// The shortest and longest a zone may water. The lower end is the burst that moves the distributor on.
pub const ZONE_SECONDS: RangeInclusive<u32> = 10..=3600;

/// The zone the distributor will water next.
///
/// On disk this says `Unknown` for the whole of a run: nothing can sense the distributor, so a daemon that dies
/// half way must not wake up believing an old position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Position {
	Known(usize),
	Unknown,
}

/// Why the fault sensor is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fault {
	/// A fresh install: nobody has confirmed where the distributor stands.
	Unaligned,
	/// The daemon died in the middle of a run.
	Interrupted,
	/// The home hub did not answer a sync. No water was asked for.
	SyncFailed,
	/// The state could not be saved.
	PersistFailed,
	/// The valve closed while a zone was watering.
	UnexpectedClose,
	/// No longer raised. Zone 1 used to be home, and resting anywhere else was a fault. A state file written then
	/// may still say so, and it is dropped when the daemon starts.
	AwayFromHome,
	OpenNotConfirmed,
	CloseNotConfirmed,
	/// The valve opened without us asking: the Aqua's button, a schedule, another app.
	UnexpectedOpen,
}

impl fmt::Display for Fault {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Fault::Unaligned => "the distributor has never been aligned",
			Fault::Interrupted => "the daemon stopped in the middle of a run",
			Fault::SyncFailed => "the home hub did not answer",
			Fault::PersistFailed => "the state could not be saved",
			Fault::UnexpectedClose => "the valve closed while a zone was watering",
			Fault::AwayFromHome => "the distributor is not on zone 1",
			Fault::OpenNotConfirmed => "the valve did not report open",
			Fault::CloseNotConfirmed => "the valve did not report closed",
			Fault::UnexpectedOpen => "the valve was opened by something else",
		})
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
	/// Seconds of water per zone.
	pub durations: [u32; ZONES],
	pub position: Position,
	pub fault: Option<Fault>,
}

impl State {
	/// A fresh install. Nothing may run until somebody confirms the distributor is on zone 1.
	pub fn new(seconds: u32) -> Self {
		State {
			durations: [seconds; ZONES],
			position: Position::Unknown,
			fault: Some(Fault::Unaligned),
		}
	}

	fn validate(&self) -> Result<()> {
		if let Some(seconds) = self.durations.iter().find(|seconds| !ZONE_SECONDS.contains(seconds)) {
			return Err(format!("a zone time of {seconds}s is outside {ZONE_SECONDS:?}").into());
		}
		match self.position {
			Position::Known(zone) if zone >= ZONES => Err(format!("zone {zone} does not exist").into()),
			_ => Ok(()),
		}
	}
}

/// The file the state lives in.
pub struct Store {
	path: PathBuf,
}

impl Store {
	pub fn new(folder: &Path) -> Self {
		Store {
			path: folder.join("state.json"),
		}
	}

	/// `None` on a fresh install. A file that is there but cannot be trusted is an error: it is never quietly
	/// replaced by defaults, because the position in it is the only record there is.
	pub fn load(&self) -> Result<Option<State>> {
		let json = match fs::read(&self.path) {
			Ok(json) => json,
			Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
			Err(error) => return Err(format!("cannot read {}: {error}", self.path.display()).into()),
		};
		let state: State =
			serde_json::from_slice(&json).map_err(|error| format!("{} is not valid: {error}", self.path.display()))?;
		state.validate().map_err(|error| format!("{} is not valid: {error}", self.path.display()))?;
		Ok(Some(state))
	}

	/// Written next to the real file, flushed to disk, then renamed over it, so a crash leaves the old or the new
	/// state and never half of one. The folder is flushed too: until then a power cut could still undo the rename.
	pub fn save(&self, state: &State) -> Result<()> {
		let draft = self.path.with_extension("json.tmp");
		let mut file = File::create(&draft)?;
		file.write_all(&serde_json::to_vec_pretty(state)?)?;
		file.sync_all()?;
		fs::rename(&draft, &self.path)?;
		if let Some(folder) = self.path.parent() {
			File::open(folder)?.sync_all()?;
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicU32, Ordering};

	use super::*;
	use crate::program::FIRST;

	/// A folder of its own for one test, removed again when the test ends.
	struct Folder(PathBuf);

	impl Folder {
		fn new() -> Self {
			static COUNTER: AtomicU32 = AtomicU32::new(0);
			let name = format!("irrigation-state-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst));
			let path = std::env::temp_dir().join(name);
			fs::create_dir_all(&path).unwrap();
			Folder(path)
		}

		fn write(&self, json: &str) -> Store {
			fs::write(self.0.join("state.json"), json).unwrap();
			Store::new(&self.0)
		}
	}

	impl Drop for Folder {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	#[test]
	fn a_fresh_install_has_no_state() {
		let folder = Folder::new();
		assert_eq!(Store::new(&folder.0).load().unwrap(), None);
	}

	#[test]
	fn a_fresh_install_may_not_run() {
		let state = State::new(3600);
		assert_eq!(state.position, Position::Unknown);
		assert_eq!(state.fault, Some(Fault::Unaligned));
	}

	#[test]
	fn what_is_saved_is_loaded_again() {
		let folder = Folder::new();
		let store = Store::new(&folder.0);
		let state = State {
			durations: [600, 1200, 1800, 3600],
			position: Position::Known(2),
			fault: Some(Fault::UnexpectedClose),
		};

		store.save(&state).unwrap();
		assert_eq!(store.load().unwrap(), Some(state));
		assert!(!folder.0.join("state.json.tmp").exists(), "the draft must not be left behind");
	}

	#[test]
	fn saving_replaces_the_previous_state() {
		let folder = Folder::new();
		let store = Store::new(&folder.0);
		let mut state = State::new(3600);
		store.save(&state).unwrap();

		state.position = Position::Known(FIRST);
		state.fault = None;
		store.save(&state).unwrap();
		assert_eq!(store.load().unwrap(), Some(state));
	}

	#[test]
	fn a_file_that_cannot_be_trusted_is_an_error_and_is_left_alone() {
		let cases = [
			("not json", "{ this is not json"),
			("empty", ""),
			("missing field", r#"{ "durations": [3600, 3600, 3600, 3600], "fault": null }"#),
			("three zones", r#"{ "durations": [3600, 3600, 3600], "position": "Unknown", "fault": null }"#),
			("zone too long", r#"{ "durations": [3601, 3600, 3600, 3600], "position": "Unknown", "fault": null }"#),
			("zone too short", r#"{ "durations": [9, 3600, 3600, 3600], "position": "Unknown", "fault": null }"#),
			(
				"zone that does not exist",
				r#"{ "durations": [3600, 3600, 3600, 3600], "position": { "Known": 4 }, "fault": null }"#,
			),
		];

		for (name, json) in cases {
			let folder = Folder::new();
			let store = folder.write(json);
			assert!(store.load().is_err(), "{name}: should be refused");
			assert_eq!(fs::read_to_string(folder.0.join("state.json")).unwrap(), json, "{name}: file was touched");
		}
	}

	#[test]
	fn a_file_from_when_zone_1_was_home_still_loads() {
		let folder = Folder::new();
		let store =
			folder.write(r#"{ "durations": [60, 60, 60, 60], "position": { "Known": 2 }, "fault": "AwayFromHome" }"#);
		assert_eq!(store.load().unwrap().unwrap().position, Position::Known(2));
	}

	#[test]
	fn a_hand_edited_file_is_accepted() {
		let folder = Folder::new();
		let store = folder.write(r#"{ "durations": [60, 60, 60, 60], "position": { "Known": 0 }, "fault": null }"#);
		let state = store.load().unwrap().unwrap();
		assert_eq!(state.durations, [60; ZONES]);
		assert_eq!(state.position, Position::Known(FIRST));
	}
}
