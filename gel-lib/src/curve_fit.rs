//! Turning a tessellated outline back into curves, the way Cedric's
//! `curvefit.py` does it.
//!
//! gel flattens every curve at import and works in polygons, so the SVG it
//! writes has no curve in it anywhere: a radius comes out as hundreds of `L`
//! segments. This puts the curves back.
//!
//! The method is not invented here. It is a port of the finish step that has
//! been running on milled layouts since 2026-11-09
//! (`tools\milling_layout\curves\curvefit.py` on the share, master copy in
//! Cedric's `Sample GEL\gel programs`), moved inside `Emit` so a layout comes
//! out of gel finished instead of needing a separate pass. Where this file
//! and that one disagree, that one is right.
//!
//! # Cubics, not arcs
//!
//! An earlier version of this fitted circular arcs and wrote SVG `A`. Arcs
//! are the better shape for CAM in principle - a post turns one into a G2/G3
//! move - but not here:
//!
//! * **Ivy does not read `A`.** It drops the whole contour, silently. A
//!   Johnsburg CSD sheet came out at 3,182 `.nc` lines against ~50,000, with
//!   no error anywhere. Geometry that vanishes without a word is worse than
//!   geometry that is 0.0002in off.
//! * Ivy emits no G2/G3 from cubics either, so the arc's one advantage does
//!   not survive the toolpath anyway.
//!
//! Cubics also fit a letterform in far fewer segments, because a letterform
//! *is* cubics - arcs have to approximate them in pieces.
//!
//! # The shape of it
//!
//! Per closed ring:
//!
//! 1. find the corners and cut there - a run is fitted only between corners,
//!    so a corner is preserved exactly rather than rounded off;
//! 2. a run whose points are all within `tolerance` of its own chord is one
//!    straight `L`;
//! 3. anything else is fitted with as few cubics as keep every point within
//!    `tolerance` (Schneider: least-squares fit, Newton reparameterisation,
//!    split at the worst point and recurse);
//! 4. a run that will not fit keeps its points as `L`s rather than being
//!    forced into a bad curve.
//!
//! # What counts as a corner
//!
//! A direction change over `corner_angle` (35 degrees), **or a segment more
//! than `long_segment` times the ring's median segment length**.
//!
//! That second rule is the one that matters, and it is the lesson that cost
//! the most. A letter's straight edge is two points a long way apart, so a
//! fitter that only looks at whether the *points* lie on a curve will happily
//! bend the edge between them - measured 0.057in out on real artwork at a
//! tolerance of 0.0002, always bowing outward, which is what Cam saw in the
//! shapes ("R is good other than the left side where its straight", "the
//! curves are also always outward more"). Cedric's agent found the same thing
//! independently on three face layouts.
//!
//! Using a multiple of the ring's own median length, rather than an absolute
//! distance, is what makes it work on artwork at any scale: the rule is "this
//! segment is unlike the rest of this outline", not "this segment is long".
//!
//! `densify` is the belt to that braces: before fitting, extra points are
//! laid along any segment longer than `densify_step`, so the fit is checked
//! *between* the original points and not only at them.

use geo::Coord;

/// One piece of an emitted path. `Line(p)` is `L p`; `Cubic(c1, c2, p)` is
/// `C c1 c2 p`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Line(Coord<f64>),
    Cubic(Coord<f64>, Coord<f64>, Coord<f64>),
}

/// Everything the fit is allowed to know. Defaults are `curvefit.py`'s.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Inches. No original point may end up further than this from the
    /// curve that replaces it.
    pub tolerance: f64,
    /// Radians. A direction change over this is a corner, and a corner is
    /// never fitted through.
    pub corner_angle: f64,
    /// A segment this many times the ring's median segment length is a
    /// corner too - a straight edge meeting a curve.
    pub long_segment: f64,
    /// Inches. Extra points are laid along any segment longer than this
    /// before fitting, so the fit is checked between the original points.
    pub densify_step: f64,
    /// Radians. A turn over this between two *long* segments is a corner
    /// even though it is under `corner_angle`. A tessellated curve has no
    /// long segments, so this cannot fire inside one.
    pub shallow_angle: f64,
    /// Inches. Directions are measured from this far away, so a jog shorter
    /// than it cannot set the direction. Offsetting on an integer grid leaves
    /// one-unit stair-steps along a curve, each a 90-120 degree turn; without
    /// this every one of them reads as a corner and the curve is cut at all
    /// of them. Two grid units by default.
    pub min_segment: f64,
    /// Recognise a braille-sized round outline and emit it as an exact
    /// circle in four cubics.
    pub dots: bool,
}

impl Options {
    pub fn new(tolerance: f64) -> Self {
        Self {
            tolerance,
            corner_angle: 35f64.to_radians(),
            long_segment: 6.0,
            densify_step: 0.01,
            shallow_angle: 10f64.to_radians(),
            min_segment: 0.0002,
            dots: true,
        }
    }
}

/// How round, and how big, a run has to be to be called a braille dot.
/// Straight off `curvefit.py`: the dots on an ADA sign are 1/16in-ish, and
/// nothing else on a layout is a 0.06-0.09in circle.
const DOT_MIN: f64 = 0.06;
const DOT_MAX: f64 = 0.09;
const DOT_SQUARENESS: f64 = 0.003;
const DOT_ROUNDNESS: f64 = 0.002;

/// Control-point offset that makes four cubics a circle, to about one part
/// in 10^4: 4/3 * (sqrt(2) - 1).
const CIRCLE_K: f64 = 0.552_284_749_8;

/// Below this many points a ring is left exactly as it came in. A short run
/// is cheap to write as lines and has nothing to gain.
const MIN_POINTS: usize = 5;

fn sub(a: Coord<f64>, b: Coord<f64>) -> Coord<f64> {
    Coord {
        x: a.x - b.x,
        y: a.y - b.y,
    }
}

fn add(a: Coord<f64>, b: Coord<f64>) -> Coord<f64> {
    Coord {
        x: a.x + b.x,
        y: a.y + b.y,
    }
}

fn scale(a: Coord<f64>, k: f64) -> Coord<f64> {
    Coord {
        x: a.x * k,
        y: a.y * k,
    }
}

fn dot(a: Coord<f64>, b: Coord<f64>) -> f64 {
    a.x * b.x + a.y * b.y
}

fn norm(a: Coord<f64>) -> f64 {
    a.x.hypot(a.y)
}

fn unit(a: Coord<f64>) -> Coord<f64> {
    let n = norm(a);
    if n > 1e-12 { scale(a, 1.0 / n) } else { a }
}

/// A closed ring as distinct points: the repeated closing point and any
/// consecutive duplicates removed.
fn distinct(points: &[Coord<f64>]) -> Vec<Coord<f64>> {
    let mut out: Vec<Coord<f64>> = Vec::with_capacity(points.len());
    for &p in points {
        if out.last().is_none_or(|&q| norm(sub(p, q)) > 1e-7) {
            out.push(p);
        }
    }
    while out.len() > 1 && norm(sub(out[0], *out.last().unwrap())) < 1e-9 {
        out.pop();
    }
    out
}

/// Cubic at `t`.
fn bezier(c: &[Coord<f64>; 4], t: f64) -> Coord<f64> {
    let m = 1.0 - t;
    let mut p = scale(c[0], m * m * m);
    p = add(p, scale(c[1], 3.0 * m * m * t));
    p = add(p, scale(c[2], 3.0 * m * t * t));
    add(p, scale(c[3], t * t * t))
}

fn bezier_d1(c: &[Coord<f64>; 4], t: f64) -> Coord<f64> {
    let m = 1.0 - t;
    let mut p = scale(sub(c[1], c[0]), 3.0 * m * m);
    p = add(p, scale(sub(c[2], c[1]), 6.0 * m * t));
    add(p, scale(sub(c[3], c[2]), 3.0 * t * t))
}

fn bezier_d2(c: &[Coord<f64>; 4], t: f64) -> Coord<f64> {
    let a = add(sub(c[2], scale(c[1], 2.0)), c[0]);
    let b = add(sub(c[3], scale(c[2], 2.0)), c[1]);
    add(scale(a, 6.0 * (1.0 - t)), scale(b, 6.0 * t))
}

/// One least-squares cubic through `points` at parameters `u`, with the
/// tangent directions fixed at both ends. Solves for how far along each
/// tangent its control point sits.
fn fit_one(
    points: &[Coord<f64>],
    u: &[f64],
    t1: Coord<f64>,
    t2: Coord<f64>,
) -> [Coord<f64>; 4] {
    let p0 = points[0];
    let p3 = *points.last().unwrap();
    let span = norm(sub(p3, p0));

    let (mut c00, mut c01, mut c11) = (0.0, 0.0, 0.0);
    let (mut x0, mut x1) = (0.0, 0.0);
    for (&p, &t) in points.iter().zip(u.iter()) {
        let m = 1.0 - t;
        let a1 = scale(t1, 3.0 * m * m * t);
        let a2 = scale(t2, 3.0 * m * t * t);
        c00 += dot(a1, a1);
        c01 += dot(a1, a2);
        c11 += dot(a2, a2);
        let base = add(
            scale(p0, m * m * m + 3.0 * m * m * t),
            scale(p3, 3.0 * m * t * t + t * t * t),
        );
        let rest = sub(p, base);
        x0 += dot(a1, rest);
        x1 += dot(a2, rest);
    }

    let det = c00 * c11 - c01 * c01;
    let (mut a1, mut a2) = if det.abs() > 1e-14 {
        (
            (x0 * c11 - x1 * c01) / det,
            (c00 * x1 - c01 * x0) / det,
        )
    } else {
        (span / 3.0, span / 3.0)
    };
    // A control point behind the start, or miles past the end, is the
    // least-squares solution telling you this run is not one cubic. Fall
    // back to the even split and let the error test split it instead.
    if a1 < 1e-6 * span || a2 < 1e-6 * span || a1 > 2.0 * span || a2 > 2.0 * span {
        a1 = span / 3.0;
        a2 = span / 3.0;
    }
    [p0, add(p0, scale(t1, a1)), add(p3, scale(t2, a2)), p3]
}

/// Schneider's fit over one smooth run.
///
/// `t1` points along the run at its start, `t2` points back along it at its
/// end. Six Newton passes, then either accept, or split at the worst point
/// and fit the halves.
fn fit_run(
    points: &[Coord<f64>],
    t1: Coord<f64>,
    t2: Coord<f64>,
    options: &Options,
    depth: usize,
) -> Vec<Segment> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![Segment::Line(points[1])];
    }

    let mut distance = Vec::with_capacity(n);
    let mut total = 0.0;
    distance.push(0.0);
    for pair in points.windows(2) {
        total += norm(sub(pair[1], pair[0]));
        distance.push(total);
    }
    if total < 1e-9 {
        return Vec::new();
    }
    let mut u: Vec<f64> = distance.iter().map(|d| d / total).collect();

    let mut best: Option<([Coord<f64>; 4], f64, usize)> = None;
    for _ in 0..6 {
        let c = fit_one(points, &u, t1, t2);
        let mut worst = 0.0;
        let mut at = 0;
        for (i, (&p, &t)) in points.iter().zip(u.iter()).enumerate() {
            let e = norm(sub(bezier(&c, t), p));
            if e > worst {
                worst = e;
                at = i;
            }
        }
        if best.is_none_or(|(_, e, _)| worst < e) {
            best = Some((c, worst, at));
        }
        if worst <= options.tolerance {
            break;
        }
        // Newton reparameterisation: slide each point's parameter towards
        // its true foot on the curve, so the next least-squares pass is
        // solving a better-posed problem.
        let mut next = Vec::with_capacity(n);
        for (&p, &t) in points.iter().zip(u.iter()) {
            let q = sub(bezier(&c, t), p);
            let q1 = bezier_d1(&c, t);
            let q2 = bezier_d2(&c, t);
            let den = dot(q1, q1) + dot(q, q2);
            let step = if den.abs() > 1e-12 {
                dot(q, q1) / den
            } else {
                0.0
            };
            next.push((t - step).clamp(0.0, 1.0));
        }
        next[0] = 0.0;
        *next.last_mut().unwrap() = 1.0;
        if next.windows(2).any(|w| w[1] <= w[0]) {
            break;
        }
        u = next;
    }

    let (c, error, at) = best.unwrap();
    if error <= options.tolerance || n <= 3 || depth > 30 {
        if error > options.tolerance {
            // Giving up is a real answer: the points are exact, a curve that
            // misses them is not. Soft failure, no error.
            return points[1..].iter().map(|&p| Segment::Line(p)).collect();
        }
        return vec![Segment::Cubic(c[1], c[2], c[3])];
    }

    let at = at.clamp(1, n - 2);
    let across = unit(sub(points[at + 1], points[at - 1]));
    let mut left = fit_run(&points[..=at], t1, scale(across, -1.0), options, depth + 1);
    left.extend(fit_run(&points[at..], across, t2, options, depth + 1));
    left
}

/// Extra points along long segments, so the fit is tested between the
/// original points as well as at them.
fn densify(run: &[Coord<f64>], step: f64) -> Vec<Coord<f64>> {
    let mut out = vec![run[0]];
    for pair in run.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let extra = (norm(sub(b, a)) / step).floor() as usize;
        for j in 1..=extra {
            let t = j as f64 / (extra + 1) as f64;
            out.push(add(a, scale(sub(b, a), t)));
        }
        out.push(b);
    }
    out
}

/// Is every point of the run within `tolerance` of the straight line between
/// its ends?
fn collinear(run: &[Coord<f64>], tolerance: f64) -> bool {
    let a = run[0];
    let b = *run.last().unwrap();
    let ab = sub(b, a);
    let length = norm(ab);
    // A run that starts and ends at the same point closes on itself. It is
    // never a straight line, whatever the arithmetic says.
    if length < 1e-9 {
        return false;
    }
    run.iter()
        .all(|&p| (ab.x * (p.y - a.y) - ab.y * (p.x - a.x)).abs() / length <= tolerance)
}

/// How many vertices to walk past when looking for a direction.
const LOOK: usize = 8;

/// The direction into `i`, measured from the last vertex at least `min_len`
/// back. Walking past the short segments is what stops a one-grid-unit
/// stair-step from reading as a 90 degree corner.
fn direction_back(points: &[Coord<f64>], i: usize, min_len: f64) -> Coord<f64> {
    let n = points.len();
    let mut j = i;
    for _ in 0..LOOK.min(n - 1) {
        j = (j + n - 1) % n;
        let v = sub(points[i], points[j]);
        if norm(v) >= min_len {
            return v;
        }
    }
    sub(points[i], points[(i + n - 1) % n])
}

/// The direction out of `i`, measured the same way.
fn direction_forward(points: &[Coord<f64>], i: usize, min_len: f64) -> Coord<f64> {
    let n = points.len();
    let mut j = i;
    for _ in 0..LOOK.min(n - 1) {
        j = (j + 1) % n;
        let v = sub(points[j], points[i]);
        if norm(v) >= min_len {
            return v;
        }
    }
    sub(points[(i + 1) % n], points[i])
}

/// The indices a ring must be cut at before fitting.
fn corners(points: &[Coord<f64>], options: &Options) -> Vec<usize> {
    let n = points.len();
    let lengths: Vec<f64> = (0..n)
        .map(|i| norm(sub(points[(i + 1) % n], points[i])))
        .collect();
    let mut sorted = lengths.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let long = options.long_segment * median;

    let mut out = Vec::new();
    for i in 0..n {
        let before = lengths[(i + n - 1) % n];
        let after = lengths[i];
        let incoming = direction_back(points, i, options.min_segment);
        let outgoing = direction_forward(points, i, options.min_segment);
        let cross = incoming.x * outgoing.y - incoming.y * outgoing.x;
        let angle = cross.atan2(dot(incoming, outgoing)).abs();

        // Two long segments meeting at a shallow angle. The median rule
        // cannot see this one: on a ring that is straight all the way round
        // the median is long too, so nothing is 6x it.
        let between_long_runs = before > options.densify_step
            && after > options.densify_step
            && angle > options.shallow_angle;

        if angle > options.corner_angle || between_long_runs || before > long || after > long {
            out.push(i);
        }
    }
    out
}

/// Folds a vertex into the one before it when they are closer than `within`.
///
/// Offsetting on an integer grid leaves one-unit stair-steps (0.0001in, or
/// 0.00014in on the diagonal) along every curve and at the ends of straight
/// edges. To a laser two points that close are one point, and keeping both
/// costs two sharp turns. Worse, at the end of a straight edge the jog became
/// the last segment of the curve before it, which sent that curve in
/// backwards - Larry's 0.0012in hook, 2026-12-10. With `within` no larger than
/// the tolerance, every dropped point is still within tolerance of the path.
fn merge_close(points: &[Coord<f64>], within: f64) -> Vec<Coord<f64>> {
    let mut out: Vec<Coord<f64>> = Vec::with_capacity(points.len());
    for &p in points {
        if out.last().is_none_or(|&q| norm(sub(p, q)) >= within) {
            out.push(p);
        }
    }
    // The ring closes on itself: the last point can sit on top of the first.
    while out.len() > 1 && norm(sub(out[out.len() - 1], out[0])) < within {
        out.pop();
    }
    out
}

/// The directions a run should leave its start cut along (`t1`) and arrive
/// at its end cut along (`t2`, pointing back into the run, as `fit_run`
/// wants it).
///
/// The fitter's ends used to take these from the run's own first and last
/// segment - a chord of the curve, half a step off its true tangent. Where a
/// curve runs into a straight edge that left a 0.5-2 degree break: ~2,300 of
/// the ~2,800 kinks on Larry's Minnesota job at `curves` 0.0002, 2026-12-10.
///
/// So: at a real corner (a turn over `shallow_angle`) each side keeps its own
/// direction, measured past short segments as `corners` measures it. At a
/// smooth cut both sides share ONE direction, so the path has no break there:
/// the straight run's own direction when the neighbour is emitted as a
/// straight line (the edge is exact; the curve bends to meet it), otherwise
/// the average of the two sides (the arbitrary cuts on a ring with no
/// corners).
fn cut_direction(
    points: &[Coord<f64>],
    i: usize,
    straight_before: Option<Coord<f64>>,
    straight_after: Option<Coord<f64>>,
    options: &Options,
) -> (Coord<f64>, Coord<f64>) {
    let incoming = unit(direction_back(points, i, options.min_segment));
    let outgoing = unit(direction_forward(points, i, options.min_segment));
    let cross = incoming.x * outgoing.y - incoming.y * outgoing.x;
    let turn = cross.atan2(dot(incoming, outgoing)).abs();
    if turn > options.shallow_angle {
        return (incoming, outgoing);
    }
    let shared = match (straight_before, straight_after) {
        (Some(d), _) | (None, Some(d)) => unit(d),
        (None, None) => unit(add(incoming, outgoing)),
    };
    (shared, shared)
}

/// Detects a braille dot and returns its centre and radius.
fn dot_circle(points: &[Coord<f64>]) -> Option<(Coord<f64>, f64)> {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in points {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    let (w, h) = (max_x - min_x, max_y - min_y);
    if !(DOT_MIN..=DOT_MAX).contains(&w) || (w - h).abs() >= DOT_SQUARENESS {
        return None;
    }
    let centre = Coord {
        x: (min_x + max_x) / 2.0,
        y: (min_y + max_y) / 2.0,
    };
    let radius = w / 2.0;
    points
        .iter()
        .all(|p| (norm(sub(*p, centre)) - radius).abs() < DOT_ROUNDNESS)
        .then_some((centre, radius))
}

/// A circle as four cubics, starting at its right-hand point.
fn circle_segments(centre: Coord<f64>, r: f64) -> Vec<Segment> {
    let k = CIRCLE_K * r;
    let at = |dx: f64, dy: f64| Coord {
        x: centre.x + dx,
        y: centre.y + dy,
    };
    vec![
        Segment::Cubic(at(r, k), at(k, r), at(0.0, r)),
        Segment::Cubic(at(-k, r), at(-r, k), at(-r, 0.0)),
        Segment::Cubic(at(-r, -k), at(-k, -r), at(0.0, -r)),
        Segment::Cubic(at(k, -r), at(r, -k), at(r, 0.0)),
    ]
}

/// Fits one closed ring. Returns where the path should start and what
/// follows, or `None` to leave the ring exactly as it came in.
pub fn fit_ring(points: &[Coord<f64>], options: &Options) -> Option<(Coord<f64>, Vec<Segment>)> {
    let points = merge_close(&distinct(points), options.min_segment.min(options.tolerance));
    let n = points.len();
    if n < MIN_POINTS {
        return None;
    }

    if options.dots {
        if let Some((centre, radius)) = dot_circle(&points) {
            return Some((
                Coord {
                    x: centre.x + radius,
                    y: centre.y,
                },
                circle_segments(centre, radius),
            ));
        }
    }

    let mut cuts = corners(&points, options);
    if cuts.is_empty() {
        // A ring with no corner at all - a circle, an ellipse. Cut it
        // anywhere, and opposite, so there are two runs to fit rather than
        // one that starts and ends in the same place.
        cuts = vec![0, n / 2];
    }

    let start = cuts[0];
    let rotated: Vec<Coord<f64>> = (0..=n).map(|i| points[(start + i) % n]).collect();
    let mut offsets: Vec<usize> = cuts.iter().map(|&i| (i + n - start) % n).collect();
    offsets.sort_unstable();
    offsets.dedup();
    offsets.push(n);

    // Which runs come out as straight lines - needed before fitting any of
    // them, because a curve takes its end direction from a straight
    // neighbour (`cut_direction`).
    let runs: Vec<&[Coord<f64>]> = offsets
        .windows(2)
        .map(|pair| &rotated[pair[0]..=pair[1]])
        .filter(|run| run.len() >= 2)
        .collect();
    let straight: Vec<Option<Coord<f64>>> = runs
        .iter()
        .map(|run| {
            (run.len() == 2 || collinear(run, options.tolerance))
                .then(|| sub(*run.last().unwrap(), run[0]))
        })
        .collect();
    let cut_at = |k: usize| -> usize {
        // The ring index of run k's first point.
        let first = runs[k][0];
        points.iter().position(|&p| p == first).unwrap_or(0)
    };

    let m = runs.len();
    let mut out = Vec::new();
    for k in 0..m {
        let run = runs[k];
        if straight[k].is_some() {
            out.push(Segment::Line(*run.last().unwrap()));
            continue;
        }
        let dense = densify(run, options.densify_step);
        let before = straight[(k + m - 1) % m];
        let after = straight[(k + 1) % m];
        let t1 = cut_direction(&points, cut_at(k), before, None, options).1;
        let t2 = scale(cut_direction(&points, cut_at((k + 1) % m), None, after, options).0, -1.0);
        out.extend(fit_run(&dense, t1, t2, options, 0));
    }

    (!out.is_empty()).then_some((rotated[0], out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const TOL: f64 = 0.0002;

    /// An arc of a circle, flattened the way a real tessellator working to
    /// `tolerance` would leave it.
    fn arc(centre: (f64, f64), radius: f64, from: f64, to: f64, tolerance: f64) -> Vec<Coord<f64>> {
        let stand_off = tolerance / 4.0;
        let step = 2.0 * (1.0 - stand_off / radius).clamp(-1.0, 1.0).acos();
        let count = ((to - from).abs() / step).ceil().max(3.0) as usize;
        (0..=count)
            .map(|i| {
                let t = from + (to - from) * i as f64 / count as f64;
                Coord {
                    x: centre.0 + radius * t.cos(),
                    y: centre.1 + radius * t.sin(),
                }
            })
            .collect()
    }

    /// The emitted path as dense points, so a test can measure against it
    /// without re-implementing curve geometry.
    fn flatten(start: Coord<f64>, segments: &[Segment]) -> Vec<Coord<f64>> {
        let mut out = vec![start];
        let mut at = start;
        for segment in segments {
            match *segment {
                Segment::Line(p) => {
                    out.push(p);
                    at = p;
                }
                Segment::Cubic(a, b, p) => {
                    let c = [at, a, b, p];
                    for k in 1..=64 {
                        out.push(bezier(&c, k as f64 / 64.0));
                    }
                    at = p;
                }
            }
        }
        out
    }

    fn point_to_polyline(p: Coord<f64>, line: &[Coord<f64>]) -> f64 {
        let mut best = f64::INFINITY;
        for pair in line.windows(2) {
            let v = sub(pair[1], pair[0]);
            let len = dot(v, v);
            let t = if len == 0.0 {
                0.0
            } else {
                (dot(sub(p, pair[0]), v) / len).clamp(0.0, 1.0)
            };
            best = best.min(norm(sub(p, add(pair[0], scale(v, t)))));
        }
        best
    }

    /// Worst distance from the INPUT polyline - sampled along its segments,
    /// not only at its vertices - to the emitted path. Checking only the
    /// vertices asks the question the fitter already answered, and is how a
    /// 0.057in error once measured as 0.00005in.
    fn worst_deviation(input: &[Coord<f64>], start: Coord<f64>, segments: &[Segment]) -> f64 {
        let fitted = flatten(start, segments);
        let mut worst: f64 = 0.0;
        let mut ring = input.to_vec();
        ring.push(input[0]);
        for pair in ring.windows(2) {
            for k in 0..=8 {
                let t = k as f64 / 8.0;
                let p = add(pair[0], scale(sub(pair[1], pair[0]), t));
                worst = worst.max(point_to_polyline(p, &fitted));
            }
        }
        worst
    }

    /// A letter stem: 1/8in rounded bottom corners, a 3/4in straight bottom
    /// edge, square top.
    fn stem() -> Vec<Coord<f64>> {
        stem_at(TOL)
    }

    /// The stem with its corners tessellated for `tolerance`: chords that sag
    /// a quarter of it inside the true arc, as a tessellator working to that
    /// tolerance would leave them.
    fn stem_at(tolerance: f64) -> Vec<Coord<f64>> {
        let mut points = vec![Coord { x: 0.0, y: 0.5 }];
        points.extend(arc((0.125, 0.125), 0.125, PI, 1.5 * PI, tolerance));
        points.push(Coord { x: 0.875, y: 0.0 });
        points.extend(arc((0.875, 0.125), 0.125, 1.5 * PI, 2.0 * PI, tolerance));
        points.push(Coord { x: 1.0, y: 0.5 });
        points
    }

    #[test]
    fn a_tessellated_circle_comes_back_as_curves() {
        let points = arc((0.0, 0.0), 1.0, 0.0, 2.0 * PI, TOL);
        let (start, segments) = fit_ring(&points, &Options::new(TOL)).expect("a circle fits");
        let curves = segments
            .iter()
            .filter(|s| matches!(s, Segment::Cubic(..)))
            .count();
        // A single cubic holds a 90-degree arc to about 0.00027 x radius,
        // so a unit circle at 0.0002 needs eighths, not quarters. The number
        // to care about is 316 -> ~14, not the exact count.
        assert!(
            (4..=24).contains(&curves),
            "{} points became {curves} curve(s)",
            points.len()
        );
        assert!(worst_deviation(&points, start, &segments) <= TOL);
    }

    /// The bug, as a test. A letter's straight edge is two points a long way
    /// apart; a fitter that only checks whether the points lie on a curve
    /// bends the edge between them.
    #[test]
    fn a_straight_edge_between_two_corners_stays_straight() {
        let points = stem();
        let (start, segments) = fit_ring(&points, &Options::new(TOL)).expect("a stem fits");
        let flat = flatten(start, &segments);
        // The bottom edge runs y = 0 from x = 0.125 to x = 0.875. Nothing on
        // the emitted path may leave it.
        let bulge = flat
            .iter()
            .filter(|p| p.x > 0.2 && p.x < 0.8)
            .map(|p| p.y.abs())
            .fold(0.0f64, f64::max);
        assert!(bulge <= TOL, "the straight edge bows {bulge}in");
    }

    #[test]
    fn the_tolerance_is_the_tolerance() {
        for tolerance in [0.0005, 0.0002, 0.0001, 0.00005] {
            // Tessellated for the tolerance under test. With the 0.0002
            // stem the input's own chords sag 0.00005in, so at a 0.00005
            // fit the test measured the input's error, not the fit's: a fit
            // that follows the true arc (as the curve now does from a
            // straight edge into a corner) read as 0.000068.
            let points = stem_at(tolerance);
            let (start, segments) =
                fit_ring(&points, &Options::new(tolerance)).expect("a stem fits");
            let worst = worst_deviation(&points, start, &segments);
            assert!(
                worst <= tolerance,
                "asked for {tolerance}, got {worst}"
            );
        }
    }

    #[test]
    fn a_square_keeps_its_four_straight_sides() {
        // Points along each side, so the ring is long enough to be fitted at
        // all - the question is whether the fit leaves it alone.
        let mut points = Vec::new();
        for side in 0..4 {
            for k in 0..4 {
                let t = k as f64 / 4.0;
                points.push(match side {
                    0 => Coord { x: t, y: 0.0 },
                    1 => Coord { x: 1.0, y: t },
                    2 => Coord { x: 1.0 - t, y: 1.0 },
                    _ => Coord { x: 0.0, y: 1.0 - t },
                });
            }
        }
        let (_, segments) = fit_ring(&points, &Options::new(TOL)).expect("a square fits");
        assert_eq!(segments.len(), 4, "got {segments:?}");
        assert!(segments.iter().all(|s| matches!(s, Segment::Line(_))));
    }

    #[test]
    fn a_braille_dot_becomes_an_exact_circle() {
        let points = arc((3.0, 4.0), 0.0375, 0.0, 2.0 * PI, TOL);
        let (start, segments) = fit_ring(&points, &Options::new(TOL)).expect("a dot fits");
        assert_eq!(segments.len(), 4, "a circle is four cubics: {segments:?}");
        assert!(segments.iter().all(|s| matches!(s, Segment::Cubic(..))));
        assert!((start.x - 3.0375).abs() < 1e-9 && (start.y - 4.0).abs() < 1e-9);
        assert!(worst_deviation(&points, start, &segments) <= TOL);
    }

    /// Something only a hair bigger than a dot must not be rounded into one.
    #[test]
    fn a_shape_outside_the_dot_window_is_fitted_normally() {
        let points = arc((0.0, 0.0), 0.2, 0.0, 2.0 * PI, TOL);
        let (_, segments) = fit_ring(&points, &Options::new(TOL)).unwrap();
        assert_ne!(segments.len(), 4, "0.4in circle was taken for a dot");
    }

    #[test]
    fn a_corner_is_not_rounded_off() {
        // Two straight runs meeting at a right angle, each with enough
        // points to tempt a fit.
        let mut points = Vec::new();
        for k in 0..=8 {
            points.push(Coord { x: k as f64 / 8.0, y: 0.0 });
        }
        for k in 1..=8 {
            points.push(Coord { x: 1.0, y: k as f64 / 8.0 });
        }
        for k in 1..=8 {
            points.push(Coord { x: 1.0 - k as f64 / 8.0, y: 1.0 });
        }
        for k in 1..8 {
            points.push(Coord { x: 0.0, y: 1.0 - k as f64 / 8.0 });
        }
        let (start, segments) = fit_ring(&points, &Options::new(TOL)).unwrap();
        let flat = flatten(start, &segments);
        let corner = Coord { x: 1.0, y: 0.0 };
        assert!(
            flat.iter().any(|p| norm(sub(*p, corner)) < 1e-9),
            "the corner at (1, 0) was cut"
        );
    }

    /// These two guard the *properties*; they are not proof the rules are
    /// load-bearing - neither synthetic ring I could build reproduced the
    /// real failure. The evidence for the rules is the end-to-end A/B on
    /// Larry's Minnesota job: with them 26,506 moves / 2,834 tangent breaks,
    /// without them 31,621 / 2,950 (his published figures, reproduced to the
    /// digit).
    ///
    /// Larry's "4", 2026-12-10: the diagonal meets the short left edge at
    /// about 30 degrees. That is under `corner_angle`, and on a ring that is
    /// straight the whole way round the median segment is long too, so
    /// nothing is 6x it either. Both guards missed it and the fitter ran
    /// through a corner, laying the diagonal down as collinear cubics with a
    /// cluster of points at the tip.
    #[test]
    fn a_shallow_corner_between_two_long_edges_is_a_corner() {
        // A thin wedge: out along x, back at 30 degrees. Every edge straight.
        let tip = Coord { x: 0.0, y: 0.0 };
        let angle = 30f64.to_radians();
        // Quantised onto the grid, as everything that has been through an
        // offset is. Perfectly exact edges are collapsed by `collinear`
        // before the fitter ever sees them, which is not the case Larry hit.
        let grid = 0.0001;
        let snap = |v: f64| (v / grid).round() * grid;
        let mut points = Vec::new();
        for i in 1..=20 {
            let t = i as f64 * 0.06;
            points.push(Coord {
                x: snap(t),
                y: snap(0.0),
            });
        }
        for i in (1..=20).rev() {
            let t = i as f64 * 0.06;
            points.push(Coord {
                x: snap(t * angle.cos()),
                y: snap(t * angle.sin()),
            });
        }
        points.push(tip);

        let (_, segments) = fit_ring(&points, &Options::new(0.0002)).expect("should fit");
        let curved = segments
            .iter()
            .filter(|s| matches!(s, Segment::Cubic(..)))
            .count();
        assert_eq!(
            curved, 0,
            "a wedge of straight edges must stay straight, got {segments:?}"
        );
    }

    /// Offsetting on an integer grid leaves one-unit jogs along a curve, each
    /// a sharp turn. Measured from one vertex to the next they look like
    /// corners, and cutting the fit at every one shatters the curve - the
    /// letter o went to 87 nodes with 85 tangent breaks at `curves` 0.0001.
    /// Directions are taken from `min_segment` away so the jogs are seen for
    /// what they are.
    #[test]
    fn grid_stair_steps_do_not_shatter_a_curve() {
        let grid = 0.0001;
        let radius = 0.18;
        let count = 400;
        let points: Vec<Coord<f64>> = (0..count)
            .map(|i| {
                let t = i as f64 / count as f64 * std::f64::consts::TAU;
                // Quantised onto the grid, exactly as an offset leaves it.
                Coord {
                    x: ((radius * t.cos()) / grid).round() * grid,
                    y: ((radius * t.sin()) / grid).round() * grid,
                }
            })
            .collect();

        let (_, segments) = fit_ring(&points, &Options::new(0.0002)).expect("should fit");
        assert!(
            segments.len() <= 24,
            "a quantised circle should stay a handful of curves, got {}",
            segments.len()
        );
        let lines = segments
            .iter()
            .filter(|s| matches!(s, Segment::Line(_)))
            .count();
        assert!(
            lines <= 2,
            "the fitter should not fall back to lines on a quantised circle, got {lines}"
        );
    }

    #[test]
    fn a_ring_too_short_to_fit_is_left_alone() {
        let points = vec![
            Coord { x: 0.0, y: 0.0 },
            Coord { x: 1.0, y: 0.0 },
            Coord { x: 1.0, y: 1.0 },
        ];
        assert_eq!(fit_ring(&points, &Options::new(TOL)), None);
    }

    /// Cedric's rule, isolated: a segment far longer than the rest of the
    /// ring is a break, whatever the angle there looks like. Relative to the
    /// ring's own median, so it works on artwork at any scale.
    #[test]
    fn a_long_segment_breaks_the_run_at_any_scale() {
        for scale_factor in [0.1, 1.0, 50.0] {
            let mut points: Vec<Coord<f64>> =
                arc((0.0, 0.0), 1.0, 0.0, PI, TOL)
                    .into_iter()
                    .map(|p| Coord {
                        x: p.x * scale_factor,
                        y: p.y * scale_factor,
                    })
                    .collect();
            // Close it with one long straight segment across the diameter.
            points.pop();
            let (start, segments) = fit_ring(&points, &Options::new(TOL)).unwrap();
            let flat = flatten(start, &segments);
            let worst = flat
                .iter()
                .filter(|p| p.y.abs() < 1e-9 * scale_factor.max(1.0))
                .count();
            assert!(worst >= 2, "scale {scale_factor}: the diameter vanished");
            assert!(
                worst_deviation(&points, start, &segments) <= TOL,
                "scale {scale_factor}"
            );
        }
    }

    /// Tangent at the start / end of an emitted segment, pointing forward.
    fn tangents_of(from: Coord<f64>, segment: &Segment) -> (Coord<f64>, Coord<f64>) {
        match *segment {
            Segment::Line(p) => (sub(p, from), sub(p, from)),
            Segment::Cubic(a, b, p) => (
                if norm(sub(a, from)) > 1e-15 { sub(a, from) } else { sub(b, from) },
                if norm(sub(p, b)) > 1e-15 { sub(p, b) } else { sub(p, a) },
            ),
        }
    }

    /// Every join between a straight line and a curve, as the turn in
    /// degrees from one to the next. Corners between two lines are not joins
    /// of this kind and are skipped.
    fn line_curve_turns(start: Coord<f64>, segments: &[Segment]) -> Vec<f64> {
        let mut from = start;
        let mut spans = Vec::new();
        for s in segments {
            let (a, b) = tangents_of(from, s);
            spans.push((matches!(s, Segment::Line(_)), a, b));
            from = match *s {
                Segment::Line(p) | Segment::Cubic(_, _, p) => p,
            };
        }
        let mut turns = Vec::new();
        for i in 0..spans.len() {
            let (line_before, _, out) = spans[(i + spans.len() - 1) % spans.len()];
            let (line_after, inc, _) = spans[i];
            if line_before != line_after {
                let cross = out.x * inc.y - out.y * inc.x;
                turns.push(cross.atan2(dot(out, inc)).abs().to_degrees());
            }
        }
        turns
    }

    /// The stem's straight edges run into its rounded corners tangentially -
    /// so the emitted path must too. Taking the curve's end direction from
    /// its own first chord left a 1-2 degree break at every such join, which
    /// was ~2,300 of the ~2,800 kinks on Larry's Minnesota job.
    #[test]
    fn a_straight_edge_flows_into_a_curve_without_a_break() {
        let points = stem();
        let (start, segments) = fit_ring(&points, &Options::new(TOL)).expect("a stem fits");
        let turns = line_curve_turns(start, &segments);
        assert!(!turns.is_empty(), "expected line/curve joins, got {segments:?}");
        for t in &turns {
            assert!(*t < 0.5, "a {t:.2} degree break where a line meets a curve: {turns:?}");
        }
        assert!(worst_deviation(&points, start, &segments) <= TOL);
    }

    /// Larry's hook, 2026-12-10, rebuilt: a curve whose last segment is a
    /// one-grid-unit diagonal stair-step, then a long straight edge carrying
    /// on in the curve's direction. Taking the curve's arrival direction from
    /// that jog sent it in backwards, through a 0.0012in hook.
    #[test]
    fn a_stair_step_before_a_straight_edge_does_not_hook() {
        let grid = 0.0001;
        let snap = |v: f64| (v / grid).round() * grid;
        let mut points: Vec<Coord<f64>> = arc((0.0, 0.0), 0.3, 0.0, 35f64.to_radians(), TOL)
            .into_iter()
            .map(|p| Coord { x: snap(p.x), y: snap(p.y) })
            .collect();
        let end = *points.last().unwrap();
        let jog = Coord { x: end.x - grid, y: end.y - grid };
        points.push(jog);
        let heading = 125f64.to_radians();
        let far = Coord {
            x: snap(jog.x + 0.45 * heading.cos()),
            y: snap(jog.y + 0.45 * heading.sin()),
        };
        points.push(far);
        points.push(Coord { x: far.x, y: -0.2 });
        points.push(Coord { x: 0.3, y: -0.2 });

        let (start, segments) = fit_ring(&points, &Options::new(TOL)).expect("should fit");
        let worst = worst_deviation(&points, start, &segments);
        assert!(worst <= 1.5 * TOL, "the fit strays {worst:.5}in - a hook: {segments:?}");
        for t in line_curve_turns(start, &segments) {
            assert!(t < 3.0, "a {t:.2} degree break at a line/curve join: {segments:?}");
        }
    }
}
