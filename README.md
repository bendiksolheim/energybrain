# energybrain

energybrain keeps a Norwegian home inside its grid-rent capacity tier (*kapasitetsledd*).
When an hour is heading over the limit, it briefly turns energy-hungry devices down, and
restores them afterwards.

It reads the house over MQTT and talks to the devices it controls:

- whole-house power from the smart meter's HAN port, through a Tibber Pulse;
- floor heating through thermostats such as the Heatit Z-TRM3 in Z-Wave JS UI;
- an air-to-air heat pump through a Tasmota IR blaster;
- EV chargers over MQTT (mapped properties), e.g. an Easee through the
  [easee-mqtt](https://github.com/bendiksolheim/easee-mqtt) bridge;
- HomeKit through Homebridge's Easy MQTT plugin.

A web app shows the house live and its history, and an MCP endpoint lets Claude explore
the data.

## How it decides

- **The bill.** The monthly capacity charge is set by the average of the month's three
  highest hours, counting only each day's highest hour.
- **The limit.** Each hour may use up to the target tier's bound (5 kWh for 2–5 kW). Two
  things raise it, because shedding below them would save nothing:
  - **Today already had a higher hour:** only each day's highest hour counts, so up to that
    level is free for the rest of the day.
  - **The target tier is lost:** once the month's three highest days add up to three times
    the bound (15 kWh for 5 kW), the month can no longer end in the target tier. The limit
    is then the next tier's bound (10 kWh), or higher if that one is lost too, until the
    month ends.

  The guard acts on that value minus a safety margin.
- **The projection.** The energy used so far this hour, plus a moving average of the current
  power for the rest of the hour. The meter is the truth; devices only tell what each one
  draws.
- **Shedding.** When the projection goes over the limit, devices are turned down in one
  priority order (**lower number first**) until the expected saving covers the excess:
  - a heater (floor heating, the heat pump) is set back by its `shed_delta`, never switched
    off; one with a power reading only while it is heating;
  - the car's charging current is stepped down to 6 A, then paused if that is allowed.

  A device goes all the way down before the next one is touched. Heaters in one
  `fair_group` take turns instead: the group has one place in the order, and within it the
  heater held least lately is shed first.
- **Restoring.** When there is room again, devices come back one step at a time, the last
  in the priority order first, at least `restore_stagger_minutes` apart. A step is
  taken only when the projection with that load back stays under the limit by a margin.
- **You win.** Raise a lowered floor, raise a set-back heat pump with its remote where the
  IR blaster sees it, or set a temporary charging limit in the charger's app, and energybrain
  leaves that device alone for a while. Any other setpoint you set becomes the device's new
  normal.
- **Safety.**
  - A stale meter restores everything.
  - Leaving active mode, or stopping the service, restores everything first.
  - Every charger limit expires by itself unless renewed.
  - Every command to a write-only heater (the IR heat pump) is sent twice, a minute apart,
    since nothing confirms it.
  - After a restart, a lowered device is picked up again rather than flapped.
- **Unreachable hours.** If even shedding everything can't save the hour, everything stays
  shed and a `limit_unreachable` event is logged.
- **Observe mode** computes and logs every decision, but writes nothing.

The full rules are in [energybrain-core](crates/core/README.md).

## Quick start

```sh
# On the server, with compose.yml, energybrain.toml and .env (see docs/running.md):
docker compose up -d
```

Then open `http://<server>:8080/`. Configuration:
[`docs/config.example.toml`](docs/config.example.toml) describes every key.

## Documentation

**Guides** (`docs/`):

| Guide | For |
|---|---|
| [running.md](docs/running.md) | Installing, upgrading, backing up, and seeing what it did |
| [house-plan.md](docs/house-plan.md) | Drawing the house on the front page |
| [development.md](docs/development.md) | Commands, tests, the coverage gate, conventions, dependencies, releases |
| [architecture/](docs/architecture/README.md) | System, engine and crate diagrams |
| [ROADMAP.md](ROADMAP.md) | What isn't built yet |

**Crates**, each with a README on what it does and why:

| Crate | |
|---|---|
| [energybrain-core](crates/core/README.md) | The pure decision core: units, time, tariff, energy, peaks, devices, the peak guard, the engine |
| [energybrain-config](crates/config/README.md) | TOML to validated configuration; devices, kinds and mapped properties |
| [energybrain-han](crates/han/README.md) | Kaifa HAN frames: the parser |
| [energybrain-mqtt](crates/mqtt/README.md) | MQTT adapter: topics, Z-Wave thermostats, HomeKit |
| [energybrain-store](crates/store/README.md) | SQLite persistence and history queries |
| [energybrain-http](crates/http/README.md) | `/healthz`, `/api/*`, and the web app's loaders |
| [energybrain-view](crates/view/README.md) | Pure presentation shared by server and browser |
| [energybrain-web](crates/web/README.md) | The Leptos web app |
| [energybrain-house](crates/house/README.md) | The house plan format and geometry |
| [energybrain-mcp](crates/mcp/README.md) | Read-only MCP server for Claude |
| [energybrain](crates/app/README.md) | The service: runtime loop and process plumbing |
