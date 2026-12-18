energybrain keeps a Norwegian house's hourly electricity use within a capacity tier. It reads
the electricity meter (HAN port) and controls heaters (floor-heating thermostats, a heat pump)
and an EV charger.
These tools are read-only; nothing here changes the house.

Concepts:
- Capacity tariff: the grid company bills a monthly tier by the average of the month's 3
  highest days, where each day counts with its highest hour's energy. kWh used in one hour
  equals the hour's average kW, so "5 kW" and "5 kWh in an hour" are the same bound. The
  `setup` tool lists the tiers and prices.
- Target tier: the tier the guard aims for (`target_tier_kw`, e.g. the 2–5 kW tier). An hour
  "within target" used at most that many kWh. Once a day has had a higher hour, the guard
  allows that much for the rest of the day (it can no longer lower that day's peak). Once
  the month's top 3 days add up to 3 × the target (the month can no longer end in the
  target tier), the guard allows the next tier's bound for the rest of the month; the
  status's `limit.basis` is then `tier_lost`.
- Guard: every few seconds it projects the hour's energy. If the projection exceeds the
  hour's limit (allowed energy minus a safety margin), it sheds devices in priority order
  (lowest number first) and releases them in reverse once there is room, one per
  `restore_stagger_min`.
- Shedding a heater sets its setpoint `shed_delta_c` below the user's setpoint (never under
  `min_setpoint_c` when set) so it stops heating; shedding the EV charger lowers its current (6 A
  minimum) or pauses it. A user who raises a shed heater's setpoint overrides the guard for a
  while.
- Modes: Active writes setpoints; Observe only computes what it would do (its "would-be"
  sheds denied nothing); Off does nothing.
- Tracked vs not measured: metered heaters, the EV charger and monitors have their own
  meters. The rest of the meter's energy is "not measured" (unmetered heaters such as the
  heat pump, lights, kitchen, …).

Times: stored in UTC; tool results give local times in the setup's `time_zone`. Days and
hours are local. Units are in the key or column name (kwh, kw, c, min, a).

Tools:
- `status`: right now.
- `setup`: configuration: tariff, target, devices, priorities, shed settings.
- `hours`: energy per hour (meter, each device, tracked, not measured, over target), or
  grouped by day, hour of day or weekday. Start here for "where does the energy go" and
  "what would it take to stay within the target"; hourly energy goes back to the first day
  energybrain ran.
- `shedding`: minutes each heater was shed (Active mode) out of the minutes sampled, per hour
  or added up by day, hour of day or weekday, with each heater's total share. Use it with
  `hours` (the same hours' energy) to judge whether the shed order works: a heater shed most
  of the evening that still uses little energy gains less than one shed less often. Samples
  are kept 90 days by default, so shed time doesn't reach further back.
- `events`: the guard's decisions one by one (shed, release, charger limit), overrides,
  unreachable limits, lost tiers (`tier_lost`: the month can no longer end in the tier the
  guard aimed for, so the limit was raised) and mode changes, with the projection, limit and
  load behind each.
  Filter by kind and device; at most 31 days and 1000 events per call.
- `month`: one month's bill basis: top 3 days, their average and the tier, hours within the
  target and what used the energy of those over it, and each day's energy and peak hour.
  Start here for "which tier am I in and why".
- `house`: storeys, rooms with their area, and which device is in which room.
