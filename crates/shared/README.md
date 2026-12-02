# shared

What every bridge in this repo needs, so the bridges themselves only describe their accessories.

| Item                          | Does                                                                                          |
| ----------------------------- | --------------------------------------------------------------------------------------------- |
| `Bridge::start(BridgeConfig)` | Starts logging, takes the instance lock, loads or creates the pairing and brings a bridge up. |
| `Bridge::add(accessory)`      | Puts an accessory on the bridge. Its id must be unique and never change.                      |
| `Bridge::run()`               | The future that serves HomeKit.                                                               |
| `Bridge::data_dir()`          | The folder holding the pairing, for a bridge that keeps files of its own next to it.          |
| `information(..)`             | The accessory information every accessory carries.                                            |
| `set_value(..)`               | Sets one characteristic of an accessory, found by the type of its service.                    |

Each bridge on one host needs its own port, device id and data folder. Only one daemon runs per data folder: a second
one refuses to start, and the lock dies with the process, so a crash never leaves it behind.
