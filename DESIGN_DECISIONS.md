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
there everything - Clipper, nesting, kerning, `AddShape` - is polygons. There
is no Bezier anywhere in the shape store, so `Emit`'s `curves` option is not
"write out the curve", it is "look at a run of points, work out what it came
from, and write that". `gel-lib/src/curve_fit.rs`.

### The method is not ours

It is a port of `curvefit.py`, the finish step Cedric has been running on
milled layouts since 2026-11-09 (`tools\milling_layout\curves` on the share).
That tool is proven on real cut work; this is the same method moved inside
`Emit` so a layout comes out of gel finished instead of needing a second pass.
Where the two disagree, it is right and this is wrong.

Verified against it on identical input, same tolerance, 2,763 shapes:

| | segments | curves | lines | self-crossing rings added |
|---|---|---|---|---|
| `curvefit.py` | 69,543 | 50,666 | 18,781 | 6 |
| gel `Emit` | 52,715 | 33,912 | 18,803 | 0 |

Line counts agree to 22 out of ~18,800, which is the part that matters: both
make the same decisions about what is straight. Their deviations are too close
to separate. gel covers the same geometry in fewer curves.

### Cubics, not arcs

An earlier version of this fitted circular arcs and wrote `A`. In principle
arcs are the better shape for CAM - a post turns one into a G2/G3 move - and
sign geometry really is circular. Two things settled it the other way:

* **Ivy does not read `A`.** It drops the whole contour, silently. A Johnsburg
  sheet came out at 3,182 `.nc` lines against about 50,000, with no error
  anywhere. Geometry that vanishes without a word is worse than geometry that
  is 0.0002 in off.
* **Ivy emits no G2/G3 from cubics either**, so the arc's one advantage never
  reached a machine.

Cubics also fit a letterform in far fewer segments, because a letterform *is*
cubics - arcs have to approximate them in pieces.

### What counts as a corner, and why it is relative

Per ring: find the corners, cut there, and fit only between them, so a corner
survives exactly rather than being rounded off. A corner is a direction change
over 35 degrees, **or a segment more than 6x the ring's median segment
length**.

That second rule is the one that matters. A letter's straight edge is two
points a long way apart, so a fitter that only asks whether the *points* lie
on a curve will bend the edge between them. Using a multiple of the ring's own
median, rather than an absolute distance, is what makes it work on artwork at
any scale: the rule is "this segment is unlike the rest of this outline", not
"this segment is long".

`densify` is the belt to those braces: before fitting, extra points are laid
along any segment longer than 0.01 in, so the fit is tested *between* the
original points and not only at them.

A run whose points all sit within tolerance of its own chord collapses to one
`L`. An earlier revision of this file listed that under "not here on purpose";
it is here now, because without it a gently curved run that is straight to
within tolerance gets written as a curve for no gain.

A run that will not fit keeps its points as `L`s rather than being forced into
a bad curve. Soft failure, never an error, never a dropped ring.

### The bug this replaced

The arc fitter checked that every point of a run sat within tolerance of its
circle, and never checked the span *between* two points. A letter's straight
edge has points only at its two ends, so `rounded corner + straight edge +
rounded corner` passed, and the edge was written as a shallow arc bowing
outward through the middle.

Cedric's agent found it independently on three face layouts (0.028 in on Hort
Museum, 0.023 in on Norfolk Fire). On the artwork here it measured **0.0570 in
at `curves: 0.0002`** and **0.0316 in at 0.0001** - and 0.0316 in at 0.00005
as well, identical to the last digit. That is the signature: the error had a
floor that did not respond to the tolerance at all, so no setting could have
dialled it out.

Two things about that episode are worth keeping:

* The patch that came with the report used a limit of `10 x tolerance`,
  because four `arc_fit` tests failed at `1 x`. Those fixtures spaced their
  points far too coarsely to be output any real tessellator produces - the
  fixtures were wrong, not the limit. Loosening to 10x would have shipped ten
  times the requested error.
* **The verifier had the same blind spot as the code.** It measured vertex-to-
  path distance, which is exactly the property the fitter enforced, so it
  confirmed the fitter against itself and reported 0.00005 in on geometry that
  was 0.028 in out. Any check of a fit has to sample *along* the input
  segments.

### What it is worth, measured

Same job, full precision. Deviation is against a `--grid 200000` polyline -
the closest thing to the artwork before any flattening - sampled along every
segment:

| `curves` | emitted | segments | worst deviation |
|---|---|---|---|
| none | 38.3 MB | 987,742 | 0.00003 in |
| 0.0005 | 2.42 MB | 25,120 | 0.00051 in |
| 0.0002 | 4.66 MB | 52,715 | 0.00021 in |
| 0.0001 | 6.06 MB | 79,003 | 0.00012 in |
| 0.00002 | 8.15 MB | 110,874 | 0.00006 in |

The tolerance is honoured and keeps being honoured all the way down. The small
overshoot is the checker's sampling, not the fit.

**The grid is not the bottleneck.** Flattening at the default 1/10000 is
already within 0.00003 in of the artwork - thirty times finer than a 0.0001
fit - so there is nothing for a finer grid to recover. Measured at 10,000 /
20,000 / 30,000 / 60,000: identical results, `Emit` 0.60 s to 1.20 s. Tighten
`curves`, not the grid.

**Measuring this is harder than it looks, twice over.** The first verifier
measured vertex-to-path distance, the exact property the arc fitter enforced,
so it confirmed the fitter against itself and reported 0.00005 in on geometry
0.028 in out. The replacement sampled along segments but flattened the emitted
curves at 0.0005 in and took the nearest point - which put a floor of half
that, 0.00025 in, under every number it produced, and made four different
tolerances look identical. Any check of a fit has to sample along the input
*and* resolve the output finer than the error being looked for.

Fitting cubics is *slower* than writing lines, unlike the arc fitter, which
paid for itself by not formatting 987,742 coordinate pairs. The file is 6x
smaller.

**`curves` is the only thing `Emit` does that is not exact**, which is why it
is off unless asked for. Rounding coordinates writes the number the geometry
already had; fitting replaces points with a curve that passes near them.

The reason to want it is the machine. A curve arriving as thousands of tiny
facets makes a laser decelerate into every one: slow cut, faceted edge. The
fitted output's shortest 1% of segments are 0.00128 in against 0.00036 in for
the raw polyline - fewer tiny moves, fewer decelerations.

### Not here on purpose

`curvefit.py` is one step of three. `finish_layout.py` also runs `corel_slim`
(one path per sign) before it and `shape_check` (repair self-crossing loops,
which make Ivy skip contours) after it, then verifies shape count, area to 1%,
winding direction and position, and prints `FINISH OK` or `FINISH FAILED`.

`Emit` does none of that. On this artwork it introduces no self-crossing rings
at all, where `curvefit.py` introduces six - but "none on this sheet" is not
"never", and there is no check standing between a bad fit and a machine. For
milled work `finish_layout.py` remains the fuller tool.
