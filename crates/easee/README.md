# energybrain-easee

The driver for an `ev_charger` device on Easee's cloud API (an Easee Charge Lite has no
local interface). It polls the charger's observations into `Input::Charger` and sends the
engine's `WriteCharger` as dynamic-current commands.

It is split like the MQTT adapter:

- `api.rs` — **pure**: request bodies, observation parsing, token lifetimes and the
  backoff schedule. Time comes in as an argument.
- `client.rs`, `link.rs` — the thin `reqwest` transport.
- `fake.rs` — a fake Easee cloud on `axum`, with scripted failures, on a free local port.
  The client and link are tested against it (no mocking crate), and its handlers count
  towards coverage, so every scripted failure is exercised.

`reqwest` is built with `default-features = false`, `rustls` and `json`. Its TLS is the
only TLS in the project: `rustls` on aws-lc-rs (built by `cc`, no cmake), verifying with
the platform's CA store (which distroless `cc` ships). `.query()` needs an extra feature, so
the observations URL is formatted by hand.

## API used

Base URL `https://api.easee.com` (`api_url`, which the tests point at `fake.rs`);
`{serial}` is the charger's serial number.

| Call | Use |
|---|---|
| `POST /api/accounts/login {userName, password}` | → `{accessToken, expiresIn, refreshToken}` |
| `POST /api/accounts/refresh_token {refreshToken}` | A new token pair. A refresh token is single use, so the newest one is always kept. |
| `GET /state/{serial}/observations?ids=…` | The reading (note `/state`, not `/api`); 100 requests per 5 min |
| `POST /api/chargers/{serial}/commands/set_dynamic_charger_current {amps, minutes}` | Our limit, cleared after `minutes`; the response `status` is 0 sent, 1 expired, 2 executed, 3 rejected |

Observations read, and the reading's property each becomes
([energybrain-core](../core/README.md)):

| Observation | Property |
|---|---|
| 109 op mode | `state`, below |
| 120 total power (kW) | `power` |
| 121 session energy (kWh) | `session_energy` |
| 48 dynamic current (A, volatile) | `limit` |
| 47 max current (A) | `ceiling` |
| 114 current offered to the car (A) | `offered` |
| 250 connected to the cloud | `reachable` (missing: reachable, since the poll itself just went through the cloud) |
| 96 reason for no current | only logged |

The op mode maps to the kind's state:

| Op mode | `state` |
|---|---|
| 0 offline, 5 error | `offline` |
| 1 disconnected, 8 deauthenticating, any code not listed | `no_car` |
| 2 awaiting start, 4 completed, 6 ready to charge, 7 awaiting authentication | `connected` |
| 3 charging | `charging` |

An unknown code counts as no car, so the guard leaves the charger alone. Observations are
reported on change, so a value can lag the app by a few seconds.

Not used:

- the `settings` endpoint: Easee says automation must not change non-volatile values, to
  spare the flash;
- `pause_charging`/`resume_charging`: a pause is `amps = 0`, which expires like any limit;
- circuit-level current;
- SignalR streaming, since the HAN meter already gives real-time power.

## Behaviour

- **Tokens** live in memory only, so a restart logs in again. They are refreshed at 80 %
  of their lifetime. A failed refresh falls back to the password, and a 401 refreshes once
  and retries the call once.
- **Polling** happens every `poll_interval_secs` (at least 10).
- **Backoff.** A failed poll (network, 5xx, 429) backs off exponentially from 30 s to
  10 min, and never less than the server's `Retry-After`. Meanwhile the engine sees the
  charger go stale and sheds floors only.
- **A write's `minutes`** are those left until its `until` when it is sent, rounded up and
  at least one. A write whose `until` has passed on the way is dropped.
- **A failed or rejected write** is only logged. The engine's actuator retries any write
  that a later poll doesn't confirm.
- **The raw value of observation 48** is logged at debug level.

## What the app's controls change

These mappings were checked by hand on 2026-11-20 and the override rule in
[`energybrain-core`](../core/README.md) depends on them:

- **"Charger limit"** (in the app's menu) is observation 47, a ceiling we never write.
- **"Temporary charging limit"** (on the main screen) is observation 48, the same dynamic
  current we write.
- **How 48 reads once the user clears it** (missing, 32, or equal to 47) wasn't checked.
  The core rule therefore treats only a value below 47 as the user's.
- **Whether the car resumes after a pause**, including after it has slept, hasn't been
  checked either. That's why `pause_allowed` is off by default.
