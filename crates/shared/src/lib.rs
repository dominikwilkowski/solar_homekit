//! What every DomSoft HomeKit bridge needs: start-up, a single-instance lock and a way to set a value.

use std::{
	fs::{self, File, TryLockError},
	mem::ManuallyDrop,
	net::IpAddr,
	path::{Path, PathBuf},
	sync::Arc,
};

use futures::{future::BoxFuture, lock::Mutex};
use hap::{
	Config as HapConfig, HapType, MacAddress, Pin,
	accessory::{AccessoryCategory, AccessoryInformation, HapAccessory, bridge::BridgeAccessory},
	server::{IpServer, Server},
	storage::{FileStorage, Storage},
};
use log::info;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// An accessory once it lives on a bridge.
pub type Accessory = Arc<Mutex<Box<dyn HapAccessory>>>;

const MANUFACTURER: &str = "DomSoft";

/// The version of the daemon. Home shows it as the bridge's firmware.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Everything that makes one bridge distinct from another on the same host.
#[derive(Debug, Clone)]
pub struct BridgeConfig {
	pub name: String,
	pub serial_number: String,
	pub pin: [u8; 8],
	pub host: IpAddr,
	pub port: u16,
	pub device_id: [u8; 6],
	/// Folder for pairing data, relative to the working directory.
	pub data_dir: PathBuf,
}

/// A running HomeKit bridge. Holds the lock that keeps a second instance out.
pub struct Bridge {
	/// Never torn down. The mDNS responder inside it panics when it is dropped after its task, and that task is
	/// part of the future from [`Bridge::run`], which borrows the bridge and so always goes first. It panics twice,
	/// which aborts the process: a daemon that was asked to stop would end as a crash, and one that failed would
	/// never get to say why. A bridge only ends with its process, so there is nothing to give back.
	server: ManuallyDrop<IpServer>,
	data_dir: PathBuf,
	_lock: File,
}

impl Bridge {
	/// Start logging, take the instance lock, load or create the pairing data and bring the bridge up.
	pub async fn start(config: BridgeConfig) -> Result<Self> {
		// Only the first bridge in a process gets to set up logging.
		let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
			.format_timestamp_millis()
			.try_init();

		let data_dir = std::env::current_dir()?.join(&config.data_dir);
		fs::create_dir_all(&data_dir)?;
		let lock = Self::lock(&data_dir)?;

		let mut storage = FileStorage::new(&data_dir).await?;
		let mut hap_config = match storage.load_config().await {
			Ok(mut hap_config) => {
				hap_config.host = config.host;
				hap_config
			},
			Err(_) => HapConfig {
				host: config.host,
				port: config.port,
				pin: Pin::new(config.pin)?,
				name: config.name.clone(),
				device_id: MacAddress::from(config.device_id),
				category: AccessoryCategory::Bridge,
				..Default::default()
			},
		};
		// A controller keeps a copy of what a bridge offers, and only reads it again when this number went up.
		if upgraded(&data_dir)? {
			hap_config.configuration_number += 1;
		}
		storage.save_config(&hap_config).await?;

		let server = IpServer::new(hap_config, storage).await?;
		server.add_accessory(BridgeAccessory::new(1, bridge_information(&config.name, &config.serial_number))?).await?;
		info!("HomeKit bridge {VERSION} started - pair with PIN {:?}", config.pin);

		Ok(Bridge {
			server: ManuallyDrop::new(server),
			data_dir,
			_lock: lock,
		})
	}

	/// Put an accessory on the bridge. Its id must be unique and stable, the bridge itself is 1.
	pub async fn add<A: HapAccessory + 'static>(&self, accessory: A) -> Result<Accessory> {
		Ok(self.server.add_accessory(accessory).await?)
	}

	/// The future that serves HomeKit. Never completes unless the server fails.
	pub fn run(&self) -> BoxFuture<'_, hap::Result<()>> {
		self.server.run_handle()
	}

	/// The absolute folder holding this bridge's pairing data.
	pub fn data_dir(&self) -> &Path {
		&self.data_dir
	}

	/// One daemon per data folder. The lock dies with the process, so a crash never leaves it behind.
	fn lock(data_dir: &Path) -> Result<File> {
		let lock = File::create(data_dir.join("lock"))?;
		match lock.try_lock() {
			Ok(()) => Ok(lock),
			Err(TryLockError::WouldBlock) => {
				Err(format!("another instance is already running on {}", data_dir.display()).into())
			},
			Err(TryLockError::Error(error)) => Err(error.into()),
		}
	}
}

/// What the bridge tells HomeKit about itself. It is the one accessory that carries the version: on any other,
/// one more thing to read would shift the ids of everything after it, and automations hang on those.
fn bridge_information(name: &str, serial_number: &str) -> AccessoryInformation {
	AccessoryInformation {
		firmware_revision: Some(VERSION.into()),
		..information(name, "DomSoft Bridge", serial_number)
	}
}

/// Whether another version ran in this folder last, or none at all. Remembers this one for the next start.
fn upgraded(data_dir: &Path) -> Result<bool> {
	let marker = data_dir.join("version");
	if fs::read_to_string(&marker).is_ok_and(|last| last == VERSION) {
		return Ok(false);
	}
	fs::write(&marker, VERSION)?;
	Ok(true)
}

/// The accessory information every DomSoft accessory carries.
pub fn information(name: &str, model: &str, serial_number: &str) -> AccessoryInformation {
	AccessoryInformation {
		name: name.into(),
		manufacturer: MANUFACTURER.into(),
		model: model.into(),
		serial_number: serial_number.into(),
		..Default::default()
	}
}

/// Set one characteristic of an accessory, found by the type of its service.
pub async fn set_value(
	accessory: &Accessory,
	service: HapType,
	characteristic: HapType,
	value: impl Into<serde_json::Value>,
) -> Result<()> {
	let mut accessory = accessory.lock().await;
	let service = accessory.get_mut_service(service).ok_or_else(|| format!("missing {service:?} service"))?;
	let characteristic = service
		.get_mut_characteristic(characteristic)
		.ok_or_else(|| format!("missing {characteristic:?} characteristic"))?;
	Ok(characteristic.set_value(value.into()).await?)
}

#[cfg(test)]
mod tests {
	use std::{net::Ipv4Addr, time::Duration};

	use super::*;

	/// A folder of its own for one test, removed again when the test ends.
	struct Folder(PathBuf);

	impl Folder {
		fn new(name: &str) -> Self {
			let path = std::env::temp_dir().join(format!("shared-{name}-{}", std::process::id()));
			fs::create_dir_all(&path).unwrap();
			Folder(path)
		}

		async fn bridge(&self) -> Bridge {
			Bridge::start(BridgeConfig {
				name: String::from("Bridge Test"),
				serial_number: String::from("BRIDGETEST0"),
				pin: [1, 1, 1, 2, 2, 3, 3, 3],
				host: IpAddr::V4(Ipv4Addr::LOCALHOST),
				port: 0,
				device_id: [10, 20, 30, 40, 50, 99],
				data_dir: self.0.clone(),
			})
			.await
			.unwrap()
		}

		/// The number that tells a controller whether to read the bridge again.
		async fn configuration_number(&self) -> u64 {
			FileStorage::new(&self.0).await.unwrap().load_config().await.unwrap().configuration_number
		}
	}

	impl Drop for Folder {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	/// What a daemon does when it leaves: the future that serves goes first, because it borrows the bridge, and
	/// the bridge goes after it.
	#[tokio::test]
	async fn a_bridge_that_has_served_can_be_dropped() {
		let folder = Folder::new("served");
		let bridge = folder.bridge().await;
		{
			let mut serving = bridge.run();
			let served = tokio::time::timeout(Duration::from_millis(200), &mut serving).await;
			assert!(served.is_err(), "a bridge serves until it is dropped");
		}
		drop(bridge);
	}

	#[test]
	fn the_version_is_one_homekit_takes_as_firmware() {
		let parts: Vec<&str> = VERSION.split('.').collect();
		assert_eq!(parts.len(), 3, "{VERSION} is not x.y.z");
		assert!(parts.iter().all(|part| part.parse::<u32>().is_ok()), "{VERSION} is not all numbers");
	}

	#[test]
	fn the_bridge_shows_the_version_as_its_firmware() {
		let information = bridge_information("Bridge Test", "BRIDGETEST0");
		assert_eq!(information.firmware_revision.as_deref(), Some(VERSION));

		let bridge = BridgeAccessory::new(1, information).unwrap();
		let mut seen = std::collections::HashSet::new();
		for service in bridge.get_services() {
			assert!(seen.insert(service.get_id()), "service id {} used twice", service.get_id());
			for characteristic in service.get_characteristics() {
				assert!(seen.insert(characteristic.get_id()), "characteristic id {} used twice", characteristic.get_id());
			}
		}
	}

	/// The firmware is a new thing for HomeKit to read, and a controller only reads a bridge again when its
	/// configuration number went up. The accessories keep the ids they have: automations hang on those.
	#[test]
	fn no_other_accessory_carries_the_version() {
		assert_eq!(information("Switch", "Test", "TEST1").firmware_revision, None);
	}

	#[test]
	fn only_another_version_counts_as_an_upgrade() {
		let folder = Folder::new("upgraded");
		assert!(upgraded(&folder.0).unwrap(), "nothing ran here before");
		assert!(!upgraded(&folder.0).unwrap(), "the same version again");

		fs::write(folder.0.join("version"), "0.0.1").unwrap();
		assert!(upgraded(&folder.0).unwrap(), "another version ran here last");
		assert!(!upgraded(&folder.0).unwrap(), "and now this one has");
	}

	#[tokio::test]
	async fn a_new_version_makes_controllers_read_the_bridge_again() {
		let folder = Folder::new("version");
		drop(folder.bridge().await);
		let installed = folder.configuration_number().await;

		drop(folder.bridge().await);
		assert_eq!(folder.configuration_number().await, installed, "a restart of the same version changes nothing");

		fs::write(folder.0.join("version"), "0.0.1").unwrap();
		drop(folder.bridge().await);
		assert_eq!(folder.configuration_number().await, installed + 1, "an upgrade raises it by one");
	}
}
