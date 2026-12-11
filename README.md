# gel

**G**eometrical **E**ngine **L**ibrary — a small instruction set for producing
production layouts from vector drawings.

You give gel an SVG and a program. The program is a JSON array of instructions
that select, measure, reshape, nest and emit geometry; gel runs it and writes
SVG files. There is no scripting host to embed and no application to drive —
the program *is* the configuration, so a layout rule can be stored in a
database, edited in a form, and run unattended.

```bash
gel-cli run programs/demo_layouts.json drawing.svg
```

## The model

**Named groups are the registers.** Every instruction reads one group and
writes another:

```json
{"Filter": {"get_group": "main", "set_group": "panels", "code": "area(i) > 1"}},
{"Offset": {"get_group": "panels", "set_group": "cut", "amount": "kerf"}},
{"Emit":   {"get_group": "cut", "out": "output/laser.svg"}}
```

A group is a list of **slots**, each holding shape indices. Slots carry
meaning: `Nest` writes one per sheet, `Filter` keeps or drops whole slots.
`main` is everything loaded from the SVG.

**Shapes are append-only.** Nothing is mutated in place — a derived shape is a
new shape — so an earlier group always still sees what it saw.

**Values are expressions, not constants.** Any numeric field is JavaScript,
evaluated against a context the program itself populates:

```json
{"RunCode": {"code": "thou = 0.001; kerf = 4 * thou; stock = 30;"}},
{"Nest": {"get_group": "cut", "set_group": "sheets",
          "sheet_width": "stock", "sheet_height": "stock", "spacing": "0.125"}}
```

`Nest` keeps the gap between parts and the margin at the stock edge apart:
`spacing` is what is held between one part and the next, `padding` is what
is kept clear inside the sheet edge, and `padding_left` / `padding_right` /
`padding_top` / `padding_bottom` override one edge where it differs. Padding
defaults to nothing, so a part may run out to the sheet edge.

Group names are templates too, so a loop can write somewhere different each
pass — `"sheet-{n}"`, `"output/plate{n + 1}.svg"`.

## Instructions

| | |
|---|---|
| **select** | `Filter` `Sort` `GroupBy` `SetOp` |
| **geometry** | `Offset` `Union` `Intersect` `Difference` `Flatten` `Copy` `Transformation` `Kerning` |
| **control** | `LoopOver` `If` `While` `Define` `Call` `RunCode` |
| **data** | `SetData` `AddShape` `AddText` |
| **output** | `Nest` `Emit` `Assert` |

`Define`/`Call` give reusable instruction sequences; composition is plain array
concatenation, so a shared library and a per-job program are joined with
`jq -s 'add' library.json job.json`.

`Assert` is the one failure that need not be fatal — it halts in debug mode and
collects a warning otherwise, because a layout with one questionable part is
still worth cutting.

## Expressions

Available inside any `code`, `condition` or numeric field:

```
area  center  frame  depth  len  shape_count  distance  group_index
fill_color  stroke_color  is_visible  get_data  color_distance
circle_metrics  offset  union  intersect  difference  flatten
```

A bare integer means a **slot of the group being iterated** inside
`Filter`/`Sort`/`GroupBy`, and a shape index outside one. The explicit forms —
`area('panels', i)` — always work.

## Crates

| | |
|---|---|
| `gel-lib` | the library. Published as the `gel` crate |
| `gel-cli` | `gel-cli run <program.json> <in.svg>` |
| `gel-mcp` | an MCP server for inspecting a drawing interactively |

`programs/` holds runnable examples, including `phase5/full.json` — a complete
job that classifies 13 signs into milled and printed parts, nests them onto
stock, and emits three layouts.

## Precision

Two numbers control how accurate the geometry is, and they are independent.

**The grid.** Every boolean and offset runs through Clipper, which works in
integers: `1/10000` of an inch by default, and the importer flattens curves to
that same tolerance. `gel-cli run --grid N` changes both for one run — one
knob, because a tessellation finer than the grid is thrown away by the first
boolean and one coarser than it is the error that dominates everything after.
`--import-tolerance IN` separates them where a program really needs that. The
ceiling is `2^30 / N` inches, past which Clipper leaves native 64-bit
arithmetic; the banner at the top of a run prints it.

**The output.** `Emit` takes `decimals` (round every coordinate; 4 is exact
against the default grid) and `curves` (fit cubic curves back onto runs of
tessellated points, to within that many inches, and write them as `C`).

Together they are the point: compute on a finer grid than the output needs,
then hand the extra fidelity back as curves instead of as coordinates.

One real job, 2,763 shapes, full precision. Deviation is measured against a
`--grid 200000` polyline - the closest thing available to the artwork before
any flattening - sampled along every segment:

| | emitted | segments | worst deviation |
|---|---|---|---|
| lines | 38.3 MB | 987,742 | 0.00003 in |
| `curves: 0.0005` | 2.42 MB | 25,120 | 0.00051 in |
| `curves: 0.0002` | 4.66 MB | 52,715 | 0.00021 in |
| `curves: 0.0001` | 6.06 MB | 79,003 | 0.00012 in |
| `curves: 0.00002` | 8.15 MB | 110,874 | 0.00006 in |

The tolerance is honoured and keeps being honoured all the way down - ask for
0.0002 and get 0.00021, ask for 0.0001 and get 0.00012. The small overshoot is
the checker's own sampling, not the fit.

Note the first row. Flattening at the default grid is already accurate to
0.00003 in, so on artwork that is only imported and emitted, raising the grid
buys nothing - measured at 10,000 / 20,000 / 30,000 and 60,000, all identical.

That is not the whole story, and the table above is not the number to design
around. **Deviation is not what a laser feels; tangent breaks are.** Once a
program *offsets* (every cut file does - kerf), the result is quantised onto
the grid, which leaves one-unit jogs along every curve. Each is a sharp turn.
Measured on a real 182-sign Trotec job:

| `curves` | grid | moves | tangent breaks |
|---|---|---|---|
| 0.0002 | 1/10,000 | 26,506 | 2,834 |
| 0.0002 | 1/20,000 + `--import-tolerance 0.000005` | 27,517 | 2,636 |
| 0.0001 | 1/10,000 | 61,918 | 13,215 |
| 0.0001 | 1/20,000 + `--import-tolerance 0.000005` | 45,369 | 4,081 |

So **a tolerance near one grid unit is the thing to avoid**: 0.0001 on the
default grid is four times worse than 0.0002, because the fit is tracking
quantisation noise instead of the shape. Keep `curves` at two grid units or
more. If a job wants a ten-thousandth, raise the grid with it.

The ceiling is the artwork. On a synthetic circle the breaks stay flat at four
while the tolerance tightens tenfold; on real artwork from a PDF they climb,
because the wobble being reproduced is genuinely there.

Fitting is *slower* than writing lines - 0.61 s against 0.35 s at full
precision - unlike the arc fitter it replaced, which paid for itself by not
formatting 987,742 coordinate pairs. The file is 6x smaller.

Loosening keeps shrinking the file rather than turning on it - 0.005 gives
510 KB and 0.02 gives 337 KB - so the limit is accuracy, not size. 0.0002 is
the default of the tool this method comes from and is proven on real cut work;
0.0001 only together with a finer grid, per the table above.

`curves` is the one thing `Emit` does that is not exact, which is why it is off
unless asked for. Rounding coordinates writes the number the geometry already
had; fitting replaces points with a curve that passes near them.

The reason to want it is the machine, not the file size. A curve arriving as
thousands of tiny straight facets makes a laser decelerate into every one of
them: the cut is slow and the edge looks faceted. Real curves cut smooth and
fast. `C` is also what every downstream tool here can actually read - the arc
fitter this replaced wrote `A`, which Ivy does not parse and drops silently,
contour and all.

## Notes

`GEL_PROFILE=1` reports per-instruction counts and time. `GEL_FONT_DIR` loads
fonts from a directory instead of the system, which is what a container needs —
text is outlined at import, so a missing font is wrong geometry rather than an
error.

A round `Offset` requires an `arc_tolerance` in drawing units, with no default.
Set it once per program (`arc_tolerance = 0.1 * thou`) and every offset
inherits it. The deliberate absence of a default is explained, with the rest of
the reasoning behind this design, in [`DESIGN_DECISIONS.md`](DESIGN_DECISIONS.md)
— worth reading before changing anything, as it records several things that
look like bugs and are not, and one or two that look fine and are not.
