# irrigation_homekit

One button waters the whole garden, and a tap on a zone waters just that one. An Eve Aqua opens and closes the tap, and a Gardena Automatic Water Distributor
behind it moves on to the next outlet every time the water stops. Four outlets are connected (1, 2, 4 and 5), and they
are zones 1 to 4 in HomeKit.

Nothing can sense which outlet the distributor is on. So the daemon follows four rules:

1. **The Synology keeps the clock.** HomeKit only relays, every automation is instant.
2. **Only what the Aqua reports is believed.** A zone's time starts when the Aqua says it is open, not when it was asked.
3. **Zone 1 is home.** Every run, cancelled or not, ends with the distributor back on zone 1.
4. **Never water blind.** If the position is unknown or the valve does not answer, it stops and waits for you.

## What appears in Home

| Accessory                                             | For                                                                                                               |
| ----------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `Run Irrigation` switch                               | On waters all zones in turn. Off cancels: no more watering, but it walks home.                                    |
| `Irrigation` sprinkler with 4 zones                   | Shows the zone in flight with a countdown. Switch a zone on to water only that one. Each zone's time is set here. |
| `Irrigation Fault` contact sensor                     | Open means something needs your attention. Home notifies when it opens.                                           |
| `Reset Irrigation Position` switch                    | "I have put the distributor on zone 1."                                                                           |
| `Water`, `Water Feedback`, `Water Sync`, `Water Stop` | Plumbing for the automations below. Put them in a room of their own, hands off.                                   |

## A run

Each zone goes through the same four steps: ask the Aqua to open, water once it reports open, ask it to close, then
keep the water off for 60 seconds so the distributor moves on. A full run with the default hour per zone takes a
little over four hours.

"Walking home" is the same steps with 10 seconds of water instead of an hour.

| You do                                              | What happens                                                                                        |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| Turn `Run Irrigation` on                            | All four zones are watered in turn. The switch turns itself off at the end.                         |
| Turn `Run Irrigation` off during a run              | **Cancel.** The zone in flight closes and the remaining zones get a 10 second burst each.           |
| Switch off the zone that is running or waiting      | **Emergency stop.** Closes now, no more water at all. The next run walks home before it waters.     |
| Switch a zone on                                    | Only that zone is watered, for its own time. See [One zone on its own](#one-zone-on-its-own).       |
| `kill` the daemon, or Ctrl-C                        | Same as the emergency stop. It exits once the valve has reported closed and 60 seconds have passed. |
| Turn `Run Irrigation` or a zone on while it is busy | Nothing. It springs back until the walk home is over.                                               |

Home has no switch for the sprinkler as a whole, which is why the emergency stop sits on a zone. During a run there
is always one to switch off: in the pause between two zones, the zone that is next shows as "Waiting".

## One zone on its own

Open the `Irrigation` tile and switch a zone on. Only that zone is watered, for its own time.

The distributor cannot jump to a zone, so it is walked there: every zone before it gets a 10 second burst. After the
zone, the ones that are left get a burst too, so it ends on zone 1 again. Each burst is followed by the 60 second
pause, so zone 3 starts about two and a half minutes after the tap, and zone 4 about three and a half.

On the way there the zone you tapped shows as "Waiting", and `Run Irrigation` is on until that zone is done. Everything
else is as in a full run: turning `Run Irrigation` off cancels and walks home, and switching off a zone that is
running or waiting is the emergency stop.

## Zone times

Open the `Irrigation` tile, pick a zone, open its settings and change **Default Run Time**. Home offers 5 minute steps
up to 1 hour. A change is saved at once, survives restarts and applies from the next run, never to the one in flight.

For anything Home does not offer, such as 1 minute zones for a test, stop the daemon and edit the seconds in
`irrigation_data/state.json`. Allowed is 10 to 3600.

"Enable Zone" in the same settings does nothing and springs back. A zone cannot be left out of its round.

## When the fault sensor opens

The reason is in the log, on a line starting with `fault:`.

| Reason in the log                          | The distributor is               | What to do                                                                                                        |
| ------------------------------------------ | -------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| the home hub did not answer                | where it was                     | Check the home hub, then run again.                                                                               |
| the state could not be saved               | where it was, or moved on by one | Check the disk. If the next start reports the position unknown, **Reset**.                                        |
| the valve closed while a zone was watering | walked home by itself            | Nothing. Find out who closed it. The next run clears it.                                                          |
| the distributor is not on zone 1           | known, after an emergency stop   | Nothing. The next run walks home first.                                                                           |
| the valve did not report open              | **unknown**                      | It keeps asking the valve to close until it reports closed. Check the Aqua's batteries and range, then **Reset**. |
| the valve did not report closed            | **unknown**                      | It keeps asking the valve to close until it reports closed. Check that the water is off, then **Reset**.          |
| the valve was opened by something else     | **unknown**                      | It is left running for whoever opened it. Then **Reset**.                                                         |
| the daemon stopped in the middle of a run  | **unknown**                      | On start it closes the valve if it is open. Then **Reset**.                                                       |
| the distributor has never been aligned     | **unknown**                      | First install. **Reset**.                                                                                         |

While the position is unknown, `Run Irrigation` springs back and nothing waters.

**Reset:**

1. Make sure the water is off.
2. Turn the distributor by hand until outlet 1 is the next to fire.
3. In the Home app, tap the `Reset Irrigation Position` tile. It is an ordinary switch, in the room the `Irrigation`
   bridge was added to.

The switch stays on while the daemon checks that the valve is closed and stays closed for 60 seconds. Then it turns
itself off and the fault sensor closes. If the valve is open or opens meanwhile, the reset is refused.

Using the Aqua's own button, the Eve app or an Eve schedule moves the distributor without the daemon knowing where to,
so it always ends in a Reset. Turn the Aqua's schedules off in Eve, and leave its own shutoff at 4 hours as a last net.

## Scenes and automations to create

Apple's Home app does not offer sprinklers when you pick what an automation controls, so the Aqua never shows up
in that list. The Eve app can put it in a scene, and Home can then run that scene.
The Aqua is called `Backyard Irrigation System` in HomeKit.

Scenes, made in the Eve app under Automation > Scenes:

| Scene                     | Sets                 |
| ------------------------- | -------------------- |
| `Irrigation On`           | Aqua on              |
| `Irrigation Off`          | Aqua off             |
| `Irrigation Feedback On`  | `Water Feedback` on  |
| `Irrigation Feedback Off` | `Water Feedback` off |

Automations. The first three are made in Home, choosing the scene at the top of the list. The other four have the Aqua
as the trigger or as a condition, and are rules in the Eve app under Automation > Rules.
Keep the daemon running while you make them: Eve locks the trigger value of an accessory it cannot reach.

| When                                               | Then                      | Made in |
| -------------------------------------------------- | ------------------------- | ------- |
| `Water` turns on                                   | `Irrigation On`           | Home    |
| `Water` turns off                                  | `Irrigation Off`          | Home    |
| `Water Stop` turns on                              | `Irrigation Off`          | Home    |
| Aqua starts running                                | `Irrigation Feedback On`  | Eve     |
| Aqua stops running                                 | `Irrigation Feedback Off` | Eve     |
| `Water Sync` turns on, and the Aqua is running     | `Irrigation Feedback On`  | Eve     |
| `Water Sync` turns on, and the Aqua is not running | `Irrigation Feedback Off` | Eve     |

## First start

1. Create the scenes and automations above, with the daemon running.
2. The fault sensor is open: nobody has said where the distributor stands. Align it and **Reset**. The sensor closes,
   and `irrigation_data/state.json` now exists.
3. Stop the daemon, set all four times in `irrigation_data/state.json` to `60`, start it again.
4. `Run Irrigation`: zones 1 to 4 fire in turn for a minute each, and it ends on zone 1.
5. Run again and cancel during zone 2: zones 3 and 4 get a short burst, it ends on zone 1.
6. Run again and switch off zone 2 while it runs: it closes, the fault sensor opens. Run again: zones 3 and 4 get a
   burst first, then the full round.
7. Press the Aqua's own button: the fault sensor opens and the valve is left alone. Close it, align, Reset.
8. `kill -9` the daemon during a zone and start it again: the valve gets closed, nothing resumes. Align, Reset.
9. Set the real times in Home.

## Deploy

Build it as described in the [root README](../../README.md#build). Stop the running one first, then copy the
binary over from the repo root:

```sh
ssh dominik@Doms-backup.local "mkdir -p /volume1/docker/irrigation_homekit && cat > /volume1/docker/irrigation_homekit/irrigation_homekit && chmod +x /volume1/docker/irrigation_homekit/irrigation_homekit" < target/x86_64-unknown-linux-musl/release/irrigation_homekit
```

To watch it in the foreground:

```sh
ssh dominik@Doms-backup.local
cd /volume1/docker/irrigation_homekit
./irrigation_homekit 2>&1 | tee -a irrigation_homekit.log
```

Pair the `Irrigation` bridge with `222-33-444`. After a start the home hub needs up to a minute before it listens
again. A run started in that time waits for it, for up to two minutes.

To stop it, `kill <pid>` and wait: it closes the valve and exits by itself, within two minutes. If the valve will not
report closed it stays and keeps asking. A second `kill` makes it leave at once, as a failure, so the boot script
below starts it again to finish the job. Never `kill -9` while it waters: the Aqua then keeps running until the daemon
is started again.

Only one instance runs per data folder, a second one refuses to start.

### Auto-start on boot

DSM > Control Panel > Task Scheduler<br>
Create > Triggered Task > User-defined script<br>
General:

- name: `Irrigation HomeKit`
- user: `root`
- event: `Boot-up`

The script starts the daemon again if it ever dies, and leaves it alone after a clean stop:

```sh
#!/bin/bash
cd /volume1/docker/irrigation_homekit
until ./irrigation_homekit >> irrigation_homekit.log 2>&1; do
	sleep 10
done &
```

### Files

The bridge listens on port `32001` and keeps its pairing in `irrigation_data/`.

The version of the daemon shows in Home as the firmware of the `Irrigation` bridge, under Home Settings > Home Hubs &
Bridges, and in the first line it logs.

`irrigation_data/state.json` holds the zone times, the position and the last fault. If it is damaged the daemon
refuses to start rather than guess. Fix it by hand, or delete it and Reset.

## Why it works this way

These were measured on the real Aqua, and the design leans on every one of them.

| What was found                                                                                    | What it led to                                                                |
| ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| Home does not offer a sprinkler as something an automation can control.                           | The Aqua is switched through scenes made in the Eve app.                      |
| The Aqua's reports follow what it does, not what it was asked: its button and shutoff show too.   | Reports are the only thing believed.                                          |
| It reports open 0.3 to 4 s after being asked, once 16 s. Closed within 2.5 s.                     | A zone's time counts from the report, and the valve gets 30 s to answer.      |
| A switch that is already off cannot say "off" again.                                              | `Water Stop` exists.                                                          |
| A sync is answered from what the hub last heard, and it says "closed" for an unreachable Aqua.    | Flat batteries show up as "the valve did not report open", not at the sync.   |
| A request to an unreachable Aqua is dropped, not queued.                                          | Nothing opens by surprise when the batteries go back in.                      |
| If the daemon dies while watering, the Aqua keeps running.                                        | On start it closes an open valve, and the Aqua's own shutoff is the last net. |
| After a restart the hub needs up to 70 s before it relays anything, and what it misses is lost.   | The hub is asked again every 30 s until it answers.                           |
| Even 1 s of water moves the distributor on, and it never missed a step with a 60 s pause.         | Walking home is 10 s bursts with 60 s between them.                           |
| A write that is refused makes HomeKit reconnect and retry, forty times in two seconds.            | Every write is accepted, and what is not acted on springs back.               |
| Home has no switch for the sprinkler as a whole, only one per zone.                               | The emergency stop sits on the zone.                                          |
| Home shows a contact sensor only as a chip at the top of the room while it is open, with no tile. | The fault is a notification first. The reason is in the log.                  |
