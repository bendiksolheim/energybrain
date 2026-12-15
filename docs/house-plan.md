# House plan

The front page can show the house as a stack of storeys seen at an angle, with rooms tinted
by their floor heating and the EV charger and other devices as icons. One storey
is drawn solid and the others faded but still coloured; the arrows beside the plan switch
storeys. The plan is a small file,
`house.toml`. You don't write it by hand: the **house-plan skill** in the Claude app writes
it from your drawings.

## 1. Install the skill (once)

    just skill

This writes `target/skill/house-plan.zip`. In the Claude app, open **Settings → Capabilities →
Skills**, upload the zip, and switch it on (code execution must be enabled). Upload it again
after the skill changes.

## 2. Make the plan

In a new chat, attach the floor plan drawings (photos, scans, PDFs or screenshots, one per
storey; sale-listing or building-permit drawings with room areas work best) and ask for an
energybrain house plan. Mention your devices and which rooms they are in. The skill reads the
drawings, checks its result, shows you a preview, and takes corrections in plain words.
When you're happy, download `house.toml`.

## 3. Upload it

On energybrain's front page, tap **Add a house plan** (later: **Change the house plan**),
choose the file, then **Check**. You'll see errors, warnings, where each device lands, and a
preview. Tap **Save**: the front page shows the plan straight away. Every saved version is kept
in the database.

## 4. Put devices in their rooms

In `energybrain.toml`, add `room = "<room id>"` to each `[[device]]` (the skill gives you the
lines), optionally `position = [x, y]` in metres, and restart energybrain. A heater (floor
heating, a heat pump) tints its whole room; other devices are icons in the room's centre or at their position. Devices
without a room stay in the device list only.

## Changing the angle or the first storey

`view = "se"` at the top of `house.toml` picks the corner of the drawing the house is seen
from (`ne`, `nw`, `se`, `sw`), and `default = true` on a storey shows that storey first. Edit
the file and upload it again.

## Format

`skills/house-plan/reference/format.md`; example: `docs/house.example.toml`. The skill's
checker (`skills/house-plan/scripts/check_plan.py`) applies the same rules as energybrain's
`energybrain-house` crate. Change both together, and the reference with them (a test parses
its example).
