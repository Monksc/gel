# gel — design decisions and gotchas

Why the instruction set looks the way it does, and the things in this codebase
that will bite you if nobody warned you.

Lives in the gel repo rather than with the layout plan because it is about
*this code*. The ISA roadmap (phases, open questions) is in
`asg-quote-cost/CLAUDE-CODE/INSTRUCTION_SET_PLAN.md`.

---

## 1. The model

**Named groups are the registers.** Every instruction is `get_group` →
`set_group`. A group is `Vec<Vec<usize>>` — a list of **slots**, each slot a
list of shape indices. Slots are meaningful: `Nest` writes one slot per sheet,
`Filter` keeps or drops whole slots.

**Shapes are append-only.** `write_result_slot` never mutates a shape in
place; it appends new ones and points a slot at them. So `Copy` really is a
copy, and an earlier group still sees the geometry it saw before.

**Instructions are externally-tagged serde enums** — `{"Filter": {...}}` —
because that is the shape ivy's existing saved settings already use. Do not
change the tagging; it would break every stored program.

**Everything numeric is an expression string**, evaluated by Boa against a
shared JS context. `"0.004"`, `"kerf"`, `"n * (sheet + gap)"` are all valid.
`RunCode` is how a program puts values into that context.

---

## 2. Decisions, and why

### `SetData` instead of `Fill` / `Outline`

Paint used to be four typed vectors (`fill_rgba`, `stroke_rgba`,
`stroke_width`, `visible`) plus two instructions. Adding "stroke dash" would
have meant a fifth vector, a third instruction and another `Emit` branch — and
milling wants tool number, feed rate and depth while 3-D print wants
orientation and supports, none of which are paint.

Now there is one `shape_data: Vec<serde_json::Map<String, Value>>`.

* `Emit` interprets `fill`, `stroke`, `stroke_width`, `visible`.
* **Every other key is written out as a `data-*` attribute**, so a milling
  tool number survives into the file for a downstream step without `Emit`
  knowing what it means.
* `SetData` **merges** rather than replaces, so setting `fill` does not drop a
  `stroke` set earlier. `null` removes a key; `replace: true` clears first.

### `Define` / `Call`, and deliberately no `Include`

Boa already gave reusable *expressions*. These give reusable *instruction
sequences*.

There is **no file loading and no `Include`**. The quote generator stores the
shared library of `Define`s and each layout program separately and
concatenates them before upload. So the server runs one self-contained file:
no filesystem access, no path resolution, and the composed program is an exact
re-runnable record of the job. Because `Define` is a plain instruction,
composition is array concatenation — `jq -s 'add' library.json layout.json`,
or `[...library, ...layout]` in Node.

**No return values.** Groups are the registers, so a function writes to
whichever group the caller names — an out-parameter. Real returns would mean
inventing anonymous temp groups and a naming scheme for them.

**Argument typing has exactly one rule.** A string that is *entirely* one
`{expression}` binds with its type intact (`"{stock}"` → the number 30); any
other string is a template producing a string (`"sheet-{n}"` → `"sheet-0"`);
non-strings bind as-is. Without this, `"{kerf}"` would arrive as `"0.125"` and
`Nest` would reject it.

**`__call` gives scratch groups.** A body writes `"tmp-{__call}"` and each
call site gets its own — locals without building a scope system.

**Redefining a name is an error**, not a silent override. The composed program
is machine-generated, so a collision is a composition bug the UI should catch
at save time.

### Templates in group names

`"sheet-{n}"` expands; `"panels"` does not. A bare string cannot be evaluated
as code because `panels` *is* a valid group name — it would have to be quoted,
breaking every existing program. `{{` and `}}` are literal braces. **A lone
`}` is an error**, so a mistyped template fails loudly instead of naming the
wrong group.

### Annotations are not shapes

`AddText` records into a flat `Vec<Annotation>`; `Emit` writes them as
`<text>` only when asked. A label is never cut, so making it geometry would
mean carrying glyph outlines — a font engine — for something the SVG viewer
renders for free. One program over one set of geometry therefore produces both
the cut file and the annotated "verbose" copy.

### `Nest` is feature-gated

Behind `--features nest`, because ivy should not compile a nesting engine it
does not use. Without the feature a program using `Nest` **fails to parse**
("unknown variant") rather than running and quietly producing an unnested
layout.

`Nest` deliberately omits `origin` and `allow_mirror`: `jagua-rs` exposes only
`allowed_orientations`, and `lbf` packs from its own origin, so both would be
accept-and-ignore. **Laser packs top-left and milling bottom-left**, so
`origin` will have to be a post-transform when milling lands.

`lbf` ("Left-Bottom-Fill") is the reference optimizer shipped with `jagua-rs`
— a greedy heuristic that places each part at the lowest-then-leftmost
feasible spot and never backtracks. It is seeded (`SmallRng::seed_from_u64(42)`)
so runs are reproducible. It is not optimal: 13 panels that fit one 30×30
sheet came out 12 + 1.

### Colours

Validated at emit time, not when set, so `SetData` stays generic. Validation
exists because **SVG renders an unrecognised colour as black** — a typo would
silently produce a wrong proof rather than an error.

---

## 3. Gotchas — read this before you debug anything

### `Data::from` REORDERS shapes

Building the containment tree renumbers them; `from_respect_indexes` returns
the mapping. **Never address a shape by a raw index in a program or a test.**
Select it by geometry. This has already produced two wrong tests that looked
like instruction bugs.

### A bare integer means a *slot*, inside an iteration

`Filter` binds `i`, `Sort` binds `l`/`r`, `GroupBy` binds `i`/`j` — all **slot
ordinals**. But `area(i)` / `depth(i)` / `get_data(i, k)` historically meant a
**shape index**. Those agree only when a group's slots are `[[0],[1],[2]...]`.

`main` is identity, so it worked there and **hid the bug for a long time**.
Any group derived from a `Filter` has non-identity indices, so the bare form
read an unrelated shape — silently. On real artwork a chained filter scored 13
where the correct answer was 39.

Fixed 2026-09-21: `Data.current_group` is set by `Filter`/`Sort`/`GroupBy`
(saved and restored, since these nest), and the eleven index-taking globals
resolve through `bare_index_targets()`. Outside an iteration there is no group
in scope and a bare integer is still a shape index.

Per-global slot semantics: `area` and `len` **sum** over the slot, `frame` is
the bounding rect of the whole slot, and `depth` / `fill_color` /
`stroke_color` / `is_visible` / `get_data` / `center` / `circle_metrics` /
`distance` answer from the **first** shape.

**Residual:** `GroupBy` binds `i` to a slot of `get_group` but `j` to a slot
of the accumulating `set_group`, and only one group can be current. `i` is
correct; address `j` explicitly as `area(set_group_name, j)`.

**When adding a global that takes an index**, route it through
`bare_index_targets()` — and note that `center`, `circle_metrics` and
`distance` do it via the shared `get_polygons()` helper, which is a second
code path that had the same bug independently.

### Miscalled globals return `0.0` instead of erroring

`area`, `len`, `frame` and `group_index` all end in `_ => 0.0`. So
`group_index('big', i)` — which needs **three** arguments — silently returns
`0`, and `area(group_index('big', i))` measures shape 0 every time. A typo
gets you a plausible number, not a failure. **Not yet fixed.**

### Templates expand in *name* fields, never in *code* fields

`{expression}` expands in group names, `Emit.out` and `SetData` string values.
It does **not** expand in `Filter.code`, `Sort.compare`, `If.condition`,
`While.condition` or `RunCode.code` — those are raw JS.

Inside a `Define`d function the parameters are already bound as JS variables,
so write the bare name:

```json
"condition": "get_data(src, 0, 'edges') == 'radial'"     ok
"condition": "get_data('{src}', 0, 'edges') == 'radial'" WRONG
```

The wrong form looks up a group literally named `{src}`, finds nothing,
returns `undefined`, and quietly takes the `else` branch. Cost real debugging
time the first time it was written.

### Geometry ops are slot-level; selection and data ops are group-level

`Offset`, `Union`, `Intersect`, `Difference`, `Copy` all default to
`get_index: 0` and act on **one slot**. `Filter`, `Sort`, `SetData` and
`SetOp` act on the **whole group**.

So applying an offset to every part in a multi-slot group needs an explicit
`LoopOver`. Writing `{"Offset": {"get_group": "parts", "set_group": "cut"}}`
against a 39-slot group silently processes one slot and produces a one-slot
result. This is the ISA's sharpest remaining ergonomic edge.

### `write_result_slot` does not touch the style vectors

It extends `shapes` and `depths` only. `Emit` reads shape data with `.get(i)`,
so a short vector is not a panic — it is silence: every derived shape emitted
unstyled. `Data::sync_style_lengths()` is called from `Instruction::query`
after **every** instruction so a new op cannot reintroduce this.

### gel's colour string is not CSS

`fill_color(i)` returns `rgba(r,g,b,a)` with a **0-255** alpha; CSS alpha is
0-1. `color_distance` parses gel's form. `Emit` converts on the way out via
`css_color_string`. Keep the internal form — existing programs compare against
it.

### `geo_clipper` quantises to 1/32768

`CLIPPER_FACTOR = 32768.0`. An offset of 0.1 comes back as 0.100006. That is
0.00003in, far below a thou, but **results are not exact** and a test
asserting equality to 1e-6 will fail.

### Erode-then-dilate silently deletes small parts

The idiom for rounding corners (see §4) removes anything narrower than `2r`
**entirely**, and it does not error — the slot is simply empty. Verified: a
4×1in part with `r = 0.63` vanished while its 6×2in neighbour survived.

### JS globals are flat

`Call` saves and restores each parameter name around the body, or a nested
call clobbers its caller's arguments on the way back out. Recursion is capped
at 64.

### `visible: false` now skips the shape entirely in `Emit`

An invisible shape should not become a cut line. This is a **behaviour change**
from before the `SetData` work — nothing in the source SVG currently sets it,
so no output moved, but be aware.

---

## 4. `CornerRadius` is not a primitive

The laser guide asks for sliders in two variants, "one with radial corners
0.63", one with 90° corners". Rounding convex corners is morphological
*opening*, and `Offset` already has a round join:

```json
{"Offset": {"get_group": "part",   "set_group": "tmp",     "amount": "-r", "join": "round"}},
{"Offset": {"get_group": "tmp",    "set_group": "rounded", "amount": "r",  "join": "round"}}
```

Verified exact on a 6×2in rectangle with `r = 0.63`: the result's area is
`12 − (4 − π)r²` to within 0.01, and the outline goes from 5 vertices to 229.

Three things this does **not** do, and they matter:

1. **Small parts vanish**, silently — see above.
2. **Only convex corners round.** Opening leaves concave corners sharp. Fine
   for a rectangular slider; not a general fillet.
3. **It removes thin features** narrower than `2r` as a side effect.

**Observed for real**, not hypothetically: a program that rounded a 4x1in and
a 6x2in part lost the small one, then failed three instructions later at
`Nest` with *"group 'cut' has no shapes"* — pointing at entirely the wrong
place. This is the strongest argument for building `Assert`.

**Downstream coupling nobody should miss:** the guide says *"Radial edges must
have 1/8" spacing in between"*, while straight edges may share a cut line. So
rounding a part's corners **changes its nesting requirement**. Whatever wraps
this idiom should `SetData` the result (e.g. `{"edges": "radial"}`) and `Nest`
should read it for spacing.

---

## 5. Performance, and why gel stays single-threaded

Written after a 2026-11-30 review of the layout agents' measurements
(`!Claude!\issues.md` #1, `tools\research\gel_and_layout_notes.md`), and
re-measured end to end the same day. This is the reasoning, so the next
person to look does not re-derive it.

**gel is single-threaded, and barely cares.** The Lambda spike on the real
C.1 job: 8 cores 63.749 s real / 63.713 s user; pinned to one core,
64.302 s. **0.9%.** rayon is in the tree through the nester, but the hot
path was `Offset` in geo_clipper.

**Two different jobs bottleneck in two different places.** C.1-shaped work
is geometry-bound (`Offset`). The 3DM layouts are JavaScript-bound: on
Winchester (101 faces, 19 987 shapes) `Filter` was ~99% of a 585 s run,
because `filter.rs` calls `context.eval(Source::from_bytes(&self.code))`
*inside* the per-slot loop — boa re-parses and re-compiles the same string
once per shape. 101 x 36 x 19 987 = ~72.7 million parses. Parsing once per
`Filter` instead takes that run to **45.9 s** with byte-identical output.
The same
pattern is in `sort.rs` (per comparison), `groupby.rs`, `transformation.rs`,
`function.rs`, `nest.rs`, `expr.rs`, `control.rs`, `run_code.rs`.

**Threads are not the answer, and the reasons are worth keeping:**

1. **Throughput is already parallel one level up.** One process per job, one
   Lambda invocation per job. Eight jobs on an eight-core box saturate it;
   splitting each job across cores then adds scheduling overhead and takes
   nothing off the clock.
2. **On Lambda you buy cores with memory, and the cheapest point is one
   vCPU.** 1769 MB = 1 vCPU ran the C.1 job in 102 s at $0.00295; 3008 MB
   ran it in 87-103 s at $0.0043-0.0050. More cores cost more and returned
   nothing, because nothing in the job could use them.
3. **`boa::Context` is not `Send`.** One per thread, each re-registering
   ~20 native closures.
4. **Every JS callable locks the shared state.** `fill_color`, `frame`,
   `area`, `depth` all take `Arc<Mutex<shapes>>` per call (`data.rs:596`
   onward). Threaded, they would serialize on that mutex - you would be
   paying for threads to queue.

**If someone revisits this**, the order is: make the shared state read-only
(`Arc<Vec<_>>`, or `RwLock` where it must stay mutable), one `Context` per
thread, then measure against the 0.9% above. It is only worth starting if a
*single* job still takes minutes on otherwise idle cores - which the
per-face filter storm in `make_3dm_program.ps1` (34 single-shape `Filter`s
per face, each scanning every shape to identify one) accounts for, and which
is fixable in that script without touching gel.

**Measured, on the Winchester v9 job, every run byte-identical:**

| program | gel at 5335a18 | + parse once per `Filter` |
|---|---|---|
| as `make_3dm_program.ps1` writes it | 585.2 s | 45.9 s |
| + the 34 per-face `Filter`s given the right `get_group` | 74.4 s | 9.1 s |
| + `Inside` in place of the containment `Filter` | 11.1 s | **2.7 s** |

585.2 s -> 2.7 s, **217x**. Three independent wins: the parse fix alone is
13x and needs no change to any saved program; the generator fix alone is
8x and needs no change to gel; `Inside` is another 3-4x on top and does the
containment test in Rust, so unlike a `Filter` it cannot slow down when
someone writes a longer predicate. `Inside` costs ~1.8-2.0 ms per call.

Beware of benchmarking two `Filter` bodies against each other before the
parse fix is in: their source *lengths* differ, so you measure parse cost
and read it as work. That mistake is what produced the "~1-3 s" estimate
`Inside` was first given, against the 6.4 s it actually saves.

**Still cheaper than threads, if more is wanted:** call a compiled
`JsFunction` instead of re-registering the global `i` per slot, and apply
the same parse-once fix to `sort.rs`, `groupby.rs` and the rest of the list
above.

## 6. Emitting curves, and the grid they are fitted from

### gel has no curve to emit, so it has to recover one

`import_svg` is handed a flattening tolerance and returns line segments. From
there everything — Clipper, nesting, kerning, `AddShape` — is polygons. There
is no Bézier anywhere in the shape store, so `Emit`'s `curves` option is not
"write out the curve", it is "look at a run of points, decide it came from an
arc, and write that arc". `gel-lib/src/arc_fit.rs`.

**Arcs, not Béziers**, even though a cubic fit compresses letterforms better.
Everything downstream of gel is CAM, and no post has a native cubic: it
re-flattens the Bézier and we are back to line segments having paid for the
fit. Arcs survive to G2/G3. And the geometry that dominates a sign — circles,
rounded corners, filleted returns — *is* circular, so the fit recovers the
original curve rather than approximating it.

### Three things that were wrong before they were right

**1. A yes/no fit finds almost nothing.** The first version asked "is this run
an arc?" and stopped at the first no. A gently curved run of four points is
within tolerance of a straight line, so it is *not* an arc — but forty points
of the same curve are. Stopping at the short span meant every fillet wider
than a few thousandths was rejected, then re-rejected one point later,
forever: 6,460 arcs recovered from a job that now yields 23,615. `check`
returns three answers, and `TooStraight` means keep looking.

**2. A 180-degree arc is a trap.** SVG stores an arc by its endpoints and
radius, so a consumer solves for the centre: `h = sqrt(r^2 - (chord/2)^2)`.
As the turn approaches 180 degrees the chord approaches `2r`, `h` approaches
zero, and `dh/dr = r/h` blows up. Fitting up to a half turn and emitting at
four decimals put real semicircles **0.022in** out of place — 224x the
tolerance they were fitted to — while every arc that turned less was inside
it. `MAX_TURN` is 120 degrees, where `h` is `r/2` and rounding stays rounding.
It costs one extra `A` on a full circle. It also pins `large-arc-flag` at 0,
which removes a second class of mirrored-output bug outright.

**3. Measuring the result needs exact arcs.** The first check flattened the
emitted arcs at 64 steps a piece and reported 0.023in of error that was its
own sampling. Compare a fitted path to its source by treating each `A` as a
real circle — angle in range, radial distance; otherwise nearer endpoint — or
the measurement is of the measurement.

### The grid is a run-time setting now

`CLIPPER_FACTOR` was a `const`. It is `clipper_factor()` over a `OnceLock`,
with `DEFAULT_CLIPPER_FACTOR` still 10^4, set by `gel-cli run --grid N`.

`OnceLock` rather than a plain static is the design, not an implementation
detail. Geometry computed on two different grids in one run does not line up,
and the failure is a hairline gap in a cut file rather than an error. Making
the setting unrepeatable means that cannot happen. It also means **no test may
call `set_clipper_factor`** — `cargo test` runs the crate's tests in one
process, so one that did would silently change the grid for every geometry
test. The validation worth testing (`check_clipper_factor`) is pure.

The import tolerance derives from the grid (`1/N`) rather than being a second
knob, because a tessellation finer than the grid is discarded by the first
boolean and one coarser than it dominates everything downstream.
`set_import_tolerance` exists for the case that really wants them apart.

A **power of ten** keeps `decimals` lossless: a multiple of 1/10000 prints
exactly as four decimals. 30000 does not — 1/30000 is 0.0000333... — so
`decimals` becomes a real rounding there. It is an order of magnitude inside
any fit tolerance, so the finer-grid-then-fit workflow is fine; it is just not
the exact round trip a power of ten gives.

### What it is worth, measured

One real job, 2,763 shapes, `styled`, `decimals: 4`:

| | segments | emitted | worst deviation |
|---|---|---|---|
| default grid, lines | 987,742 | 17.2 MB | — |
| default grid, `curves: 0.0001` | 24,826 `L` + 23,615 `A` | 1.36 MB | 0.00021 in |
| `--grid 30000`, lines | 1,689,950 | 32.9 MB | — |
| `--grid 30000`, `curves: 0.0001` | 25,228 `L` + 23,596 `A` | 1.52 MB | 0.00011 in |

12.6x smaller at the same grid, and *faster* to write than the line version —
the fitting costs less than the text it saves. Three times the working
precision costs 11% more file and halves the deviation. Both numbers are two
orders of magnitude inside the ~1/64in (0.0156in) a sign is cut to.

**`curves` is the only thing `Emit` does that is not exact**, which is why it
is off unless asked for. Rounding coordinates writes the number the geometry
already had (§ `decimals`); fitting replaces points with a curve that passes
near them. The reason to want it is less the file size than the toolpath: a
post turns `L` into G1 and `A` into G2/G3, so a radius runs as one move at
feed instead of a thousand that make the machine stutter audibly.

### Not here on purpose

Collinear-run merging. A run within tolerance of a straight line is left as
the `L`s it already was. Collapsing it to one `L` moves *corners*, not curves,
which is a different change with a different failure mode.
