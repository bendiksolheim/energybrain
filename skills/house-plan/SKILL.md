---
name: house-plan
description: Turns floor plan drawings (photos, scans, PDFs or screenshots of a house's plan, e.g. from a sale listing or building permit) into the house.toml file the energybrain web app draws as its house view. Use when the user wants a house plan, floor plan or house.toml for energybrain, or shares floor plan drawings and mentions energybrain, heating zones or their devices.
---

# House plan for energybrain

energybrain shows the house on its front page as a stack of storeys seen at an angle, with each
room tinted by the state of its floor heating, and the EV charger and other devices drawn as
icons. The plan
comes from a small TOML file, `house.toml`: storeys, and rooms as polygons in metres. Your
job is to write that file from the user's drawings, check it, show the user a preview, take
their corrections, and hand them the finished file.

The format is in `reference/format.md` (read it first). A complete example is in
`examples/house.example.toml`. `scripts/check_plan.py` checks a file exactly the way
energybrain will, and draws a preview.

## What "good" looks like

- Every storey the user cares about, every room on it, roughly to scale. ±20 cm is plenty:
  this is a status display, not a building drawing. Don't chase precision the drawing doesn't
  have.
- Rooms that share a wall share its corner coordinates **exactly**, so the plan has no gaps or
  slivers between rooms. Draw walls as single lines (use wall centrelines, or one room's
  inner edge consistently). Wall thickness does not exist in the format.
- Room names as the user knows them, in their language ("Bad", "Stue", "Vaskerom" are fine:
  names are UTF-8). Ids are lower-case ASCII (`bad`, `stue`, `vaskerom`; æ→ae, ø→o, å→a).
- `area_m2` set wherever the drawing prints an area, so the check can compare.
- The checker reports no errors and no area warnings you can't explain.

## Steps

1. **Collect the drawings and context.** Ask for one drawing per storey if you only have
   some. Ask which storeys matter (a loft nobody heats can be left out), and whether
   anything outdoors should be drawn (a driveway or carport for the EV charger, a terrace).
   If the user mentions their energybrain devices (floor heating per room, an EV charger,
   metering plugs), note which room each is in: you'll need that at the end.

2. **Read each drawing carefully before writing anything.** For every room write down: its
   name, the printed area if any (Norwegian drawings write "7,5 m²" or "BRA 7,5": comma is
   the decimal separator), and any dimension lines (often in millimetres: "2400" = 2.4 m).
   Note which rooms are neighbours and which walls line up across the storey, and which walls
   stand above each other from one storey to the next (outer walls, the stairwell).

3. **Find the scale.** Prefer dimension lines. Without them, use printed areas: take a large,
   clearly rectangular room, measure its sides in the image (pixels), and pick the scale that
   makes its area match. Cross-check with a second room. If you can run code, load the image
   (PIL) and measure pixel positions of walls instead of estimating by eye; long dark
   horizontal and vertical runs of pixels are walls. Snap coordinates to 5 cm.

4. **Line the storeys up.** All storeys share **one origin**, so the stack lines up. Pick a
   corner of an outer wall that every storey has (e.g. the top-left corner of the house on the
   main floor) as `[0, 0]`, and place every other storey relative to it: a wall above another
   wall gets the same coordinates. Drawings of different storeys are often at different scales
   or cropped differently; line them up by those shared walls, not by the edge of the image.
   If storeys share no wall at all, ask the user how they sit relative to each other.

5. **Write the outlines.** x to the right, y downwards, as on the drawing. Go around each room in order (either direction).
   Rectangles need 4 points; an L-shaped room 6. Reuse the exact numbers of shared corners.
   Small spaces (a closet, a shaft) can be merged into the room they open onto, or left out.
   Ask if unsure.

   List storeys **from the bottom up** (basement first). Mark the storey the user looks at
   most (usually the main floor) with `default = true`. Leave `view` out unless the user wants
   the house seen from another corner: `"se"` is from the drawing's bottom right; the user may
   pick the corner whose view shows the important rooms best.

6. **Check.** Save the file as `house.toml` and run:

       python3 scripts/check_plan.py house.toml preview

   - `ERROR …`: energybrain would refuse the file. Fix it and run again.
   - `WARNING room x: the outline encloses A m², the drawing says B m²`: an outline is more
     than 10 % off its printed area. Usually a misread dimension or a wrong corner. Fix it,
     or explain it (printed areas sometimes exclude a shower or a stairwell).
   - `WARNING rooms a and b overlap`: two outlines overlap by more than a wall. Fix it.
   The preview lists each room's drawn and printed area, and draws each storey in the same
   frame with the storey below as a faint dashed outline: check that the outer walls line up.

7. **Show the preview** (`preview.png` if it was written, else `preview.svg`) next to the
   user's drawing, and ask them to compare. Take corrections in their words ("the hall is
   wider", "bathroom and laundry are swapped", "skip the loft") and repeat from step 6.

8. **Hand over the file** once the user is happy. Give them `house.toml` as a file to
   download, and tell them:
   - In energybrain, open the front page and tap "Add a house plan" (or "Change the house
     plan"), choose the file, tap Check, then Save. The front page shows it straight away.
   - To put devices on the plan, add `room = "<room id>"` to each `[[device]]` in
     `energybrain.toml` and restart energybrain. Give them the exact lines for the devices
     they mentioned, using the room ids you chose, e.g.:

         [[device]]
         id = "bathroom"
         room = "bad"

     Optionally `position = [x, y]` (metres on that room's storey) puts a device's icon at
     that spot, e.g. the EV charger by the driveway's edge. A heater (floor heating, a heat
     pump) always tints its whole room.

## If it doesn't work out

If the drawings are too unclear to read (no dimensions, no areas, a blurry photo), say so
plainly, and suggest one of these:
- A better source: the sale listing's plan, or the municipality's building-permit drawings.
- The user measures a few key rooms.
- Drawing the house in an online planner (Floorplanner, magicplan) and sharing a screenshot
  with dimensions.
Don't hand over a guessed plan as if it were accurate.
