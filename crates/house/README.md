# energybrain-house

The house plan: storeys of rooms drawn as polygons in metres, read from a `house.toml`. It is
pure (no I/O); it depends on core, `serde` and `toml`.

- **The format** is specified in
  [`skills/house-plan/reference/format.md`](../../skills/house-plan/reference/format.md), with
  [`config/house.example.toml`](../../config/house.example.toml) as an example. A test here
  parses the reference's example.
- **How a plan is made and uploaded** is in [docs/house-plan.md](../../docs/house-plan.md).
- **The plan lives in the database** (`house_plans`). The repository holds only the made-up
  example.

## What it checks

`parse` rejects what can't be drawn (`HouseError`, naming the key). `House::warnings` lists
what can be drawn but looks wrong; a plan with warnings can still be saved:

- an outline's area is more than 10 % off its `area_m2`;
- two rooms on one storey overlap by more than a shared wall;
- a device is placed in a room the plan doesn't have;
- a device's `position` lies outside its room.

A device's room and position come from the energybrain configuration (`room`/`position` on
each `[[device]]`), not from the plan.

## Geometry

`geometry.rs`:

- **Coordinates.** `Point { x, y }` is in metres, with y growing downwards as on the drawing.
  Lengths cross module boundaries as the core units `Metre`/`SquareMetre`.
- **Outlines.** A closing point that repeats the first one is dropped.
- **Overlap** is measured on a 5 cm grid over the two rooms' common bounding box. Only points
  more than 5 cm inside both outlines count, so a wall drawn on both rooms isn't an overlap.
- **`Polygon::label_point`** is the deepest point on a 40 × 40 grid; ties go to the one
  nearest the centroid.

Every storey shares one origin and they are listed bottom to top, which is what lets
[`energybrain-view`](../view/README.md) draw them as a stack. `House::view` (`ne`, `nw`, `se`
or `sw`, default `se`) is the corner the stack is seen from. `House::default_storey` is the
storey marked `default = true`, else the bottom one.

## The skill's checker

`skills/house-plan/scripts/check_plan.py` (standard-library Python, outside the gate) repeats
these rules and messages, so the Claude app can check a plan before it is uploaded. **Change
both together**, and the format reference with them.
