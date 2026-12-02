//! A sprinkler with several zones. hap-rs only ships one with a single valve.

use hap::{
	HapType, Result,
	accessory::{AccessoryInformation, HapAccessory},
	characteristic::HapCharacteristic,
	service::{
		HapService, accessory_information::AccessoryInformationService, irrigation_system::IrrigationSystemService,
		label::LabelService, valve::ValveService,
	},
};
use serde::ser::{Serialize, SerializeStruct, Serializer};

const VALVE_TYPE_IRRIGATION: u8 = 1;
const LABEL_NAMESPACE_ARABIC_NUMERALS: u8 = 1;
const IS_CONFIGURED: u8 = 1;

/// One irrigation system service, linked to one valve service per zone.
#[derive(Debug, Default)]
pub struct SprinklerAccessory {
	id: u64,
	pub accessory_information: AccessoryInformationService,
	/// The sprinkler as a whole: enabled, in use, faulty.
	pub system: IrrigationSystemService,
	/// Tells Home the zones are numbered.
	pub label: LabelService,
	/// One valve per zone, in order.
	pub zones: Vec<ValveService>,
}

impl SprinklerAccessory {
	pub async fn new(id: u64, information: AccessoryInformation, zones: usize) -> Result<Self> {
		let name = information.name.clone();
		let accessory_information = information.to_service(1, id)?;

		// Instance ids are handed out by hand: a service takes its own id plus one per characteristic it could have.
		let mut next_id = 2 + accessory_information.get_characteristics().len() as u64;

		let mut system = IrrigationSystemService::new(next_id, id);
		next_id += 7;
		system.set_primary(true);
		// Capped at an hour, and a full run is longer than that.
		system.remaining_duration = None;
		if let Some(system_name) = system.name.as_mut() {
			system_name.set_value(name.into()).await?;
		}

		let mut label = LabelService::new(next_id, id);
		next_id += 2;
		label.label_namespace.set_value(LABEL_NAMESPACE_ARABIC_NUMERALS.into()).await?;

		let mut valves = Vec::with_capacity(zones);
		for number in 1..=zones {
			let mut valve = ValveService::new(next_id, id);
			next_id += 10;
			valve.status_fault = None;
			valve.valve_type.set_value(VALVE_TYPE_IRRIGATION.into()).await?;
			if let Some(is_configured) = valve.is_configured.as_mut() {
				is_configured.set_value(IS_CONFIGURED.into()).await?;
			}
			if let Some(label_index) = valve.label_index.as_mut() {
				label_index.set_value(number.into()).await?;
			}
			if let Some(valve_name) = valve.name.as_mut() {
				valve_name.set_value(format!("Zone {number}").into()).await?;
			}
			valves.push(valve);
		}
		system.set_linked_services(valves.iter().map(|valve| valve.get_id()).collect());

		Ok(Self {
			id,
			accessory_information,
			system,
			label,
			zones: valves,
		})
	}
}

impl HapAccessory for SprinklerAccessory {
	fn get_id(&self) -> u64 {
		self.id
	}

	fn set_id(&mut self, id: u64) {
		self.id = id;
	}

	fn get_service(&self, hap_type: HapType) -> Option<&dyn HapService> {
		self.get_services().into_iter().find(|service| service.get_type() == hap_type)
	}

	fn get_mut_service(&mut self, hap_type: HapType) -> Option<&mut dyn HapService> {
		self.get_mut_services().into_iter().find(|service| service.get_type() == hap_type)
	}

	fn get_services(&self) -> Vec<&dyn HapService> {
		let mut services: Vec<&dyn HapService> = vec![&self.accessory_information, &self.system, &self.label];
		services.extend(self.zones.iter().map(|valve| valve as &dyn HapService));
		services
	}

	fn get_mut_services(&mut self) -> Vec<&mut dyn HapService> {
		let mut services: Vec<&mut dyn HapService> =
			vec![&mut self.accessory_information, &mut self.system, &mut self.label];
		services.extend(self.zones.iter_mut().map(|valve| valve as &mut dyn HapService));
		services
	}
}

impl Serialize for SprinklerAccessory {
	fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
		let mut state = serializer.serialize_struct("HapAccessory", 2)?;
		state.serialize_field("aid", &self.get_id())?;
		state.serialize_field("services", &self.get_services())?;
		state.end()
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashSet;

	use shared::information;

	use super::*;

	async fn sprinkler() -> SprinklerAccessory {
		SprinklerAccessory::new(3, information("Irrigation", "test", "TEST"), 4).await.unwrap()
	}

	#[tokio::test]
	async fn every_instance_id_is_unique() {
		let sprinkler = sprinkler().await;
		let mut seen = HashSet::new();
		for service in sprinkler.get_services() {
			assert!(seen.insert(service.get_id()), "service id {} used twice", service.get_id());
			for characteristic in service.get_characteristics() {
				assert!(seen.insert(characteristic.get_id()), "characteristic id {} used twice", characteristic.get_id());
			}
		}
	}

	#[tokio::test]
	async fn system_links_to_every_zone_in_order() {
		let sprinkler = sprinkler().await;
		let valve_ids: Vec<u64> = sprinkler.zones.iter().map(|valve| valve.get_id()).collect();
		assert_eq!(valve_ids.len(), 4);
		assert_eq!(sprinkler.system.get_linked_services(), valve_ids);
		assert!(sprinkler.system.get_primary());
	}

	#[tokio::test]
	async fn zones_are_numbered_configured_irrigation_valves() {
		let mut sprinkler = sprinkler().await;
		for (index, valve) in sprinkler.zones.iter_mut().enumerate() {
			assert_eq!(valve.valve_type.get_value().await.unwrap(), 1);
			assert_eq!(valve.is_configured.as_mut().unwrap().get_value().await.unwrap(), 1);
			assert_eq!(valve.label_index.as_mut().unwrap().get_value().await.unwrap(), index as u64 + 1);
		}
	}

	/// The panel finds what it writes by type, at run time. A type that is missing would only show once deployed.
	#[tokio::test]
	async fn everything_the_panel_writes_is_there_and_takes_the_value() {
		let mut sprinkler = sprinkler().await;
		let mut writes = vec![
			(HapType::IrrigationSystem, 0, HapType::Active, serde_json::json!(1u8)),
			(HapType::IrrigationSystem, 0, HapType::InUse, serde_json::json!(1u8)),
			(HapType::IrrigationSystem, 0, HapType::StatusFault, serde_json::json!(1u8)),
		];
		for zone in 0..4 {
			writes.extend([
				(HapType::Valve, zone, HapType::Active, serde_json::json!(1u8)),
				(HapType::Valve, zone, HapType::InUse, serde_json::json!(1u8)),
				(HapType::Valve, zone, HapType::IsConfigured, serde_json::json!(1u8)),
				(HapType::Valve, zone, HapType::SetDuration, serde_json::json!(1800u32)),
				(HapType::Valve, zone, HapType::RemainingDuration, serde_json::json!(1800u32)),
			]);
		}

		for (service, nth, characteristic, value) in writes {
			let target = sprinkler
				.get_mut_services()
				.into_iter()
				.filter(|candidate| candidate.get_type() == service)
				.nth(nth)
				.unwrap_or_else(|| panic!("no {service:?} number {nth}"))
				.get_mut_characteristic(characteristic)
				.unwrap_or_else(|| panic!("{service:?} number {nth} has no {characteristic:?}"));
			target.set_value(value.clone()).await.unwrap();
			assert_eq!(target.get_value().await.unwrap(), value);
		}
	}

	#[tokio::test]
	async fn serializes_as_one_accessory_with_all_services() {
		let sprinkler = sprinkler().await;
		let json = serde_json::to_value(&sprinkler).unwrap();
		assert_eq!(json["aid"], 3);
		// information + system + label + 4 zones
		assert_eq!(json["services"].as_array().unwrap().len(), 7);
	}
}
