# house.toml

energybrain reads exactly this; unknown keys are errors. energybrain draws the storeys as a
stack seen at an angle from one corner, one storey solid and the others faded, with arrows to
switch between them.

```toml
view = "se"                   # optional, default "se": the corner of the drawing the house is
                              # seen from: "ne", "nw", "se" or "sw" (the drawing's top is north)

[[storey]]                    # one per storey, listed from the BOTTOM up
id = "ground"                 # required: a-z, 0-9, _ and - only; unique among storeys
name = "Ground floor"         # optional, defaults to the id
default = true                # optional, on at most one storey: shown first (else the bottom one)

[[storey.room]]               # at least one per storey
id = "bathroom"               # required: a-z, 0-9, _ and - only; unique in the whole house
name = "Bathroom"             # optional, defaults to the id; any language
outline = [[3, 6.5], [6, 6.5], [6, 9], [3, 9]]   # required: corners [x, y] in metres
area_m2 = 7.5                 # optional: the area printed on the drawing
outdoor = false               # optional: true for a driveway, carport or terrace (drawn dashed)
```

## Coordinates

- Metres. x grows to the right, y grows **downwards**, as on the drawing.
- **All storeys share one origin.** A wall that stands above another has the same coordinates
  on both storeys, so the storeys line up when stacked. Pick the origin from a wall that runs
  through every storey (usually an outer wall); storeys may differ in size and position, e.g.
  a basement under part of the house.
- Numbers may be integers or decimals (`3` or `3.0`).

## Outlines

- At least 3 distinct points, in order around the room (clockwise or not).
- Repeating the first point at the end is allowed (it is dropped).
- No point may repeat the one before it.
- Edges may not cross or touch each other (no figure eights, no spikes that turn back).
- The enclosed area must be at least 0.01 m².

## What energybrain refuses (errors)

Unknown keys (including an old `version` key), a `view` other than the four corners, more
than one `default` storey, a missing `id` or `outline`, bad ids, duplicate
ids, no storeys, a storey without rooms, a bad outline (above), a non-positive `area_m2`.

## What energybrain accepts but warns about

- An outline whose area is more than 10 % off its `area_m2`.
- Two rooms on one storey that overlap by more than about 10 cm (walls drawn twice are fine).
- In energybrain itself: a device whose `room` isn't in the plan, or whose `position` lies
  outside its room.

## Devices

Devices are not in this file. They are placed in `energybrain.toml`, on each device:

```toml
[[device]]
id = "bathroom"
kind = "heater"
room = "bathroom"             # a room id from house.toml
position = [4.2, 8.1]         # optional: metres on that room's storey
```

Heaters (floor heating, a heat pump) tint their whole room. Other devices (EV charger, monitors) are icons in the room's
centre, or at `position`.
