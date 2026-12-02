//! What every DomSoft HomeKit bridge needs: start-up, a single-instance lock and a way to set a value.

use std::{
	fs::{self, File, TryLockError},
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
	server: IpServer,
	data_dir: PathBuf,
	_lock: File,
}

impl Bridge {
	/// Start logging, take the instance lock, load or create the pairing data and bring the bridge up.
	pub async fn start(config: BridgeConfig) -> Result<Self> {
		env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
			.format_timestamp_millis()
			.init();

		let data_dir = std::env::current_dir()?.join(&config.data_dir);
		fs::create_dir_all(&data_dir)?;
		let lock = Self::lock(&data_dir)?;

		let mut storage = FileStorage::new(&data_dir).await?;
		let hap_config = match storage.load_config().await {
			Ok(mut hap_config) => {
				hap_config.host = config.host;
				storage.save_config(&hap_config).await?;
				hap_config
			},
			Err(_) => {
				let hap_config = HapConfig {
					host: config.host,
					port: config.port,
					pin: Pin::new(config.pin)?,
					name: config.name.clone(),
					device_id: MacAddress::from(config.device_id),
					category: AccessoryCategory::Bridge,
					..Default::default()
				};
				storage.save_config(&hap_config).await?;
				hap_config
			},
		};

		let server = IpServer::new(hap_config, storage).await?;
		server
			.add_accessory(BridgeAccessory::new(1, information(&config.name, "DomSoft Bridge", &config.serial_number))?)
			.await?;
		info!("HomeKit bridge started - pair with PIN {:?}", config.pin);

		Ok(Bridge {
			server,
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
