# Running energybrain

energybrain runs as one container on the home server (amd64). Each GitHub release publishes
an image to Docker Hub as `bendiksolheim/energybrain`, and [`compose.yml`](compose.yml) in
this folder runs it.

## Tags

Releases are numbered 1, 2, 3, … with no minor or patch part.

| Tag | Points at |
|---|---|
| `3` | Exactly that release |
| `4-rc.1` | A pre-release |
| `latest` | The newest release that isn't a pre-release |

Pin a number such as `3` in production, so an upgrade only happens when you change the tag.

## First start

On the server, make a directory with three files:

```sh
mkdir -p ~/energybrain && cd ~/energybrain

# 1. The compose file
curl -fsSLo compose.yml \
  https://raw.githubusercontent.com/bendiksolheim/energybrain/main/docs/compose.yml

# 2. The configuration: start from the example and edit it for your house
curl -fsSLo energybrain.toml \
  https://raw.githubusercontent.com/bendiksolheim/energybrain/main/docs/config.example.toml

# 3. The credentials (kept out of the config file)
cat > .env <<'ENV'
ENERGYBRAIN_MQTT_USERNAME=...
ENERGYBRAIN_MQTT_PASSWORD=...
# Only with an ev_charger device:
# ENERGYBRAIN_EASEE_USERNAME=...
# ENERGYBRAIN_EASEE_PASSWORD=...
ENV
chmod 600 .env

docker compose up -d
docker compose logs -f
```

The config must keep the container paths the compose file expects:

- `[http] listen = "0.0.0.0:8080"`. With `127.0.0.1` the published port can't reach it.
- `[store] path = "/data/energybrain.db"`, so the database ends up on the volume.

Every key is described in [`config.example.toml`](config.example.toml). Unknown keys and
bad values stop startup with the key named in the log, so `docker compose logs` is the first
place to look if the container keeps restarting.

To build the image from a checkout instead of pulling it:

```sh
docker compose -f deploy/docker-compose.yml up -d --build
```

Without Docker, run `cargo leptos build --release` in the checkout, then
`target/release/energybrain path/to/config.toml` from the same directory (the web app's
files are read from `target/site`; see [crates/app](../crates/app/README.md)).

## Is it running?

```sh
curl -s http://localhost:8080/healthz              # 200, or 503 with the reasons
curl -s http://localhost:8080/api/state | jq .     # mode, this hour, limit, devices
```

`/healthz` returns 503 until the first meter reading arrives and whenever MQTT is
disconnected. If it stays 503, check the broker address and credentials, and that the Tibber
Pulse publishes to `[meter] topic`.

The web app is at `http://<host>:8080/`. Its minute graphs fill in from the first start
on; `store.sample_retention_days` sets how long they are kept, at about 0.5 MB a day in
`/data`.

**On a phone.** The web app can be installed: in Safari on iOS, open it, tap Share → *Add to
Home Screen*. It then opens full screen with its own icon. Behind a reverse proxy (e.g. for
HTTPS), turn off response buffering for `/api/stream` (nginx: `proxy_buffering off;`), or the
live status arrives in bursts.

## Modes

A first start is in **observe mode**: energybrain computes and reports everything, but
writes nothing. To switch, use the HomeKit switch (`energybrain/active`) or publish `off`,
`observe` or `active` to `energybrain/mode/set`. The mode is persisted. Leaving active mode
restores every device energybrain lowered first.

## What did it do?

- **The web app.** `/events` lists each day's decisions (shed, release, override,
  unreachable hour, mode change), filterable by kind and device. `/energy` shows the hours
  against the limit, and `/devices/<id>` shows one device's day.
- **`/api/events`**, from the command line:

  ```sh
  # The last week's decisions:
  curl -s "http://localhost:8080/api/events?since=$(date -u -d '7 days ago' +%FT%TZ)&limit=1000" \
    | jq -r '.[] | [.at, .mode, .kind.type, (.kind.event.type // ""), (.kind.event.device // .kind.device // "")] | @tsv'

  # Hours where even shedding everything wasn't enough:
  curl -s 'http://localhost:8080/api/events?limit=1000' \
    | jq '[.[] | select(.kind.event.type == "limit_unreachable")]'
  ```

- **An LLM.** Connect Claude to `/mcp` ([crates/mcp](../crates/mcp/README.md)) and ask about
  hours over the target, shedding and what used the energy.

## Day to day

| Task | Command |
|---|---|
| Logs | `docker compose logs -f` |
| Upgrade | Change the tag in `compose.yml` (or keep `latest`), then `docker compose pull && docker compose up -d` |
| Stop | `docker compose stop`. SIGTERM restores every lowered device first, and waits to repeat a heat pump's restore. |
| Config change | Edit `energybrain.toml`, then `docker compose restart` |
| Back up the database | `docker compose cp energybrain:/data/energybrain.db ./backup.db`, ideally while stopped |

- **The data volume.** `energybrain-data` holds the SQLite database: hourly energy (so the
  month's peaks), each device's learned state, the mode, the event log, the minute samples and
  the house plan. Removing it (`docker compose down -v`) starts all of that over.
- **A directory instead of a volume.** The container runs as the distroless `nonroot` user
  (uid 65532). If you swap the named volume for a bind mount such as `./data:/data`, make that
  directory writable for it first: `sudo chown 65532:65532 data`.
- **Logs.** The image logs JSON (`ENERGYBRAIN_LOG_FORMAT=json`). Set it to `text` for
  readable lines, and `RUST_LOG=debug` for more detail.
