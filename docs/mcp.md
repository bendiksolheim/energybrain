# Exploring the data with Claude (MCP)

energybrain serves a read-only [MCP](https://modelcontextprotocol.io) server at `/mcp` on its
HTTP port, so an LLM client can look at the data and discuss it with you: your hourly use, how
much of it is measured by a device of its own, shedding, and what reaching a lower capacity tier
would take. Nothing it offers can change the house. Design: PLAN.md §16.

It's meant for the LAN, like the web app: no authentication.

## Tools

| Tool | What it answers |
|---|---|
| `status` | right now: mode, this hour's energy and limit, tier, every device's state |
| `setup` | the configuration: tariff tiers, target, guard tuning, devices with priorities and shed settings |
| `hours` | energy per hour: the meter, each device, tracked, not measured, over the target; or grouped by day, hour of day or weekday |
| `shedding` | minutes each floor was shed (Active mode) of the minutes sampled, per hour or grouped like `hours`, with each floor's share |
| `events` | the guard's decisions, overrides, unreachable limits and mode changes, filtered by kind and device |
| `month` | a month's top days, tier and price, hours within the target and what used the rest, each day's energy and peak |
| `house` | the house plan's storeys and rooms (with area) and which device is in which room | The server also sends
the client a short explanation of the domain (tiers, the guard, shedding, modes).

Things to ask: *"Which hours went over 5 kWh last week, and what used the energy?"*, *"What
does a typical weekday look like by hour, and how much of it is the heat pump and other
untracked loads?"*, *"How far am I from staying within the 2–5 kW tier every hour?"*,
*"Which floor is shed most in the evenings, and would a different priority order save more?"*,
*"Why did the guard shed the bathroom so often yesterday?"*

## Allowed host names

The endpoint checks the `Host` header against `[http] mcp_allowed_hosts`, which guards against
DNS rebinding from a web page. List the names your client uses to reach energybrain:

```toml
[http]
listen = "0.0.0.0:8080"
mcp_allowed_hosts = ["192.168.1.20", "192.168.1.20:8080", "energybrain.lan"]
```

An empty list (the default) accepts any name.

## Claude Code

Claude Code runs on your machine, so it reaches the LAN directly:

```sh
claude mcp add --transport http energybrain http://192.168.1.20:8080/mcp
```

## Claude Desktop

Desktop's *connectors* (Settings → Connectors → Add custom connector) are reached from
Anthropic's servers, which can't see your LAN. Use a local server instead, bridged to HTTP by
[`mcp-remote`](https://www.npmjs.com/package/mcp-remote) (needs Node.js). In Settings →
Developer → Edit Config (`claude_desktop_config.json`):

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

Restart Claude Desktop; energybrain's tools appear under the tools menu. If the phone's HTTPS
reverse proxy (PLAN.md §14) is reachable from the computer, its `https://…/mcp` URL works too
(without `--allow-http`); add its name to `mcp_allowed_hosts`.

## Trying it against the simulator

`just dev` serves the simulated house on port 8082 with any host allowed:

```sh
claude mcp add --transport http energybrain-dev http://localhost:8082/mcp
```
