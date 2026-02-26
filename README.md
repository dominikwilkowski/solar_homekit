```
 ███████╗  ██████╗  ██╗       █████╗  ██████╗
 ██╔════╝ ██╔═══██╗ ██║      ██╔══██╗ ██╔══██╗
 ███████╗ ██║   ██║ ██║      ███████║ ██████╔╝
 ╚════██║ ██║   ██║ ██║      ██╔══██║ ██╔══██╗
 ███████║ ╚██████╔╝ ███████╗ ██║  ██║ ██║  ██║
 ╚══════╝  ╚═════╝  ╚══════╝ ╚═╝  ╚═╝ ╚═╝  ╚═╝

 ██╗  ██╗  ██████╗  ███╗   ███╗ ███████╗ ██╗  ██╗ ██╗ ████████╗
 ██║  ██║ ██╔═══██╗ ████╗ ████║ ██╔════╝ ██║ ██╔╝ ██║ ╚══██╔══╝
 ███████║ ██║   ██║ ██╔████╔██║ █████╗   █████╔╝  ██║    ██║
 ██╔══██║ ██║   ██║ ██║╚██╔╝██║ ██╔══╝   ██╔═██╗  ██║    ██║
 ██║  ██║ ╚██████╔╝ ██║ ╚═╝ ██║ ███████╗ ██║  ██╗ ██║    ██║
 ╚═╝  ╚═╝  ╚═════╝  ╚═╝     ╚═╝ ╚══════╝ ╚═╝  ╚═╝ ╚═╝    ╚═╝
```

> This is my personal HomeKit sensor that reports what my solar produced to HomeKit

It uses my Synology DS224+ to host the binary and then queries my Sungrow inverters (one hybrid) and registers a HomeKit
bridge with two sensors plus one per inverter to make daily/total kWh and current kWh per inverter available as lux
color temperature (as wattage isn't supported at this time).
With this setup I get to add HomeKit automation that will trigger when my solar produces above or below a certain
amount.

## HomeKit setup

After installing the system I get two light sensors that show me, in lux, how much energy my solar is producing and how
much electricity is being exported.
The display of those values is almost real-time with a refresh rate of 10s (which can be changed).

![Screenshot of the Home app section labeled ‘Garage’ showing two light sensor tiles: ‘Export Real-time’ reading 207 lux and ‘Production Real-time’ reading 884 lux.](assets/hk_export.png)

Once you have this, you can use the sensor values for your automation.

You get to choose from the two sensors:

![Screenshot of an iOS Home automation setup screen titled 'Sensor Automation' prompting 'Choose the sensor that will start this automation,' showing a list of sensors with radio buttons: Export Real-time, Production Real-time and others; Back and Next buttons at the top.](assets/hk_sensor_choice.png)

You can choose to act on (not) enough export or production:

![Screenshot of the iOS Home app ‘Accessory Automation’ setup: trigger set to ‘Garage Export Real-time’ with ‘Light Level’ condition selected as ‘Rises Above 3,000 lux’ (value shown in a picker). ‘Time’ is set to Any and ‘People’ is Off, with Back and Next buttons at the top.](assets/hk_automation_config.png)

To make an automation that makes sense to you:

![Screenshot of an iOS Home automation details screen titled ‘Solar Export Fan’. The trigger reads ‘Light Level Rises Above 3,000 lux in Garage’. An accessory under ‘Under House’ shows ‘Fan — Turn On’. Options include ‘Select Accessories and Scenes…’, ‘Test This Automation’, and a ‘Turn Off’ setting set to Never.](assets/hk_automation.png)

## Deploy

### Dependencies

```sh
rustup target add x86_64-unknown-linux-musl
brew install messense/macos-cross-toolchains/x86_64-unknown-linux-musl
```

Cross compiling solar_homekit to Synology DS224+

```sh
cargo build --release --target x86_64-unknown-linux-musl
```

Copy the binary over

```sh
ssh dominik@10.0.0.2 "cat > /volume1/docker/solar_homekit/solar_homekit && chmod +x /volume1/docker/solar_homekit/solar_homekit" < /Users/dominik/Sites/solar_homekit/target/x86_64-unknown-linux-musl/release/solar_homekit

ssh dominik@10.0.0.2
cd /volume1/docker/solar_homekit
./solar_homekit >> solar_homekit.log 2>&1 &

# check if running
ps -ef | grep solar_homekit
tail -f solar_homekit.log

# kill running
ps -ef | grep solar_homekit
kill <pid>
```

### Auto-start on boot

DSM > Control Panel > Task Scheduler<br>
Create > Triggered Task > User-defined script<br>
General:
	- name: `Solar HomeKit`
	- user: `root`
	- event: `Boot-up`
Task Settings script:

```sh
#!/bin/bash
cd /volume1/docker/solar_homekit
./solar_homekit >> /volume1/docker/solar_homekit/solar_homekit.log 2>&1 &
```
