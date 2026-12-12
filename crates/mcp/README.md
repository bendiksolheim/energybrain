# energybrain-mcp

A read-only [MCP](https://modelcontextprotocol.io) server at `/mcp`, on energybrain's HTTP
port. It lets an LLM client (Claude Code, Claude Desktop) look at the data and discuss it:
hourly use and how much of it a device measures, shedding, and what a lower capacity tier
would take. No tool changes anything. Like the web app, it is meant for the LAN and has no
authentication.

## Tools

| Tool | Answers |
|---|---|
| `status` | Right now: the `/api/state` JSON |
| `setup` | The configuration: tariff tiers, target, margins, guard tuning, every device with kind, priority, shed settings, setpoint bounds, learned heating power and room |
| `hours(from?, to?, group?)` | Per hour: meter kWh and its quality, each device's kWh, tracked, not measured, over the target. Grouped by `day` (with its peak hour), or averaged by `hour_of_day` or `weekday`. |
| `shedding(from?, to?, group?)` | Minutes each floor was shed in Active mode, out of the minutes sampled, per hour or grouped, with each floor's total and share |
| `events(from?, to?, kind?, device?)` | The guard's decisions, overrides, unreachable limits and mode changes, oldest first |
| `month(month?)` | Top days, average, tier and price; hours within the target and what used the energy of those over it; each day's energy and peak hour |
| `house` | The plan's storeys and rooms (with area), the devices in each, and configured devices without a room |

At `initialize` the server also sends [`src/instructions.md`](src/instructions.md): the
domain (capacity tariff, target tier, shedding, priorities, overrides, modes, "not
measured") and which tool answers what.

## Output

- **Tables are CSV** under a few `#` note lines. Column names carry the unit (`meter_kwh`,
  `bathroom_kwh`, `shed_min`), and times are local (`2026-12-09 17:00`). A repeated hour on
  the DST fall-back day carries its UTC offset. The JSON API's `{"value", "unit"}` is for
  programs; CSV is compact and reads well for an LLM.
- **`status`, `setup` and `house` are JSON.**
- **The finest grain is the hour.** No minute samples are exposed.
- **Dates are local and inclusive.** The default range is the last 7 days.
- **Range limits:**
  - `hours` per hour: at most 31 days; grouped: up to 366 days;
  - `shedding`: the same limits as `hours`;
  - `events`: at most 31 days and 1000 events (the newest, with a note when more match).
- **Grouped `hours`** count only hours with meter data, and a device's missing hour as 0. The
  device columns and `not_measured` therefore add up to the meter, except where
  `not_measured` would be negative and is shown as 0.
- **Shedding** reaches back as far as the minute samples are kept (`store.sample_retention_days`).
  Hourly energy is kept forever.

## Connecting

The endpoint checks the `Host` header against `[http] mcp_allowed_hosts` (rmcp's protection
against DNS rebinding from a web page). List every name a client uses, e.g.
`["192.168.1.20", "192.168.1.20:8080", "energybrain.lan"]`. An empty list accepts any name.

**Claude Code** runs on your machine, so it reaches the LAN directly:

```sh
claude mcp add --transport http energybrain http://192.168.1.20:8080/mcp
```

**Claude Desktop**'s custom connectors are reached from Anthropic's servers, which can't see
the LAN. Use a local server bridged to HTTP by
[`mcp-remote`](https://www.npmjs.com/package/mcp-remote) (needs Node.js). Add it in Settings →
Developer → Edit Config (`claude_desktop_config.json`), then restart Desktop:

```json
{
  "mcpServers": {
    "energybrain": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://192.168.1.20:8080/mcp", "--allow-http"]
    }
  }
}
```

An HTTPS reverse proxy reachable from the computer works too: use its `https://…/mcp` URL
without `--allow-http`, and add its name to `mcp_allowed_hosts`.

**Against the simulator:** `just dev` serves on port 8082 with any host allowed:
`claude mcp add --transport http energybrain-dev http://localhost:8082/mcp`.

Questions it is built for:

- *"Which hours went over 5 kWh last week, and what used the energy?"*
- *"What does a typical weekday look like by hour, and how much of it isn't measured?"*
- *"Which floor is shed most in the evenings, and would a different priority order spread
  it better?"*

## How it's built

- **The SDK** is the official Rust one, `rmcp`, built with `default-features = false` and the
  features `server`, `macros` and `transport-streamable-http-server`. Hand-rolling JSON-RPC
  would mean tracking the protocol's versions ourselves.
- **Stateless:** no sessions, JSON responses.
- **Reads** go through `energybrain_http::AppState`: the same history query, status `watch`
  and `Site` as the web app.
- **Tables** are pure functions of `History`, `Site` and `Status`, snapshot-tested with
  `insta`.
- **The server tests** run rmcp's own client (a dev-dependency, `client` +
  `transport-streamable-http-client-reqwest`) against the router on a free port, so the tests
  don't hard-code protocol details.
