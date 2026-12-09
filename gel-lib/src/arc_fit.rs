//! Fitting circular arcs back onto tessellated point runs.
//!
//! Every curve gel ever sees arrives already destroyed. `import_svg` hands
//! `depth_tree` a 0.0001in tolerance and gets back line segments, and from
//! there the whole pipeline - Clipper, nesting, kerning - is polygons only.
//! There is no curve in the shape store to emit, so emitting one means
//! *recovering* it: look at a run of points, decide it came from an arc, and
//! write the arc.
//!
//! That is worth doing for two reasons, and the second is the real one.
//!
//! * A tessellated 1in circle at 0.0001in is about 90 segments. One `A`
//!   command replaces ~45 of them, and a layout is mostly rounded corners
//!   and letterforms.
//! * A laser or router post-processor turns `L` into G1 and `A` into G2/G3.
//!   Fed line segments it issues one short move per segment, which is what
//!   makes a machine stutter audibly around a radius; fed an arc it issues
//!   one move and runs it at feed.
//!
//! # Why arcs and not Béziers
//!
//! A cubic fit (Schneider's) compresses letterforms better - a glyph's
//! outline *is* Béziers, and refitting arcs to them needs several arcs per
//! original curve. But every consumer downstream of gel is CAM, and no CAM
//! post has a native cubic: it re-flattens the Bézier and we are back to
//! line segments having paid for the fit. Arcs survive to G-code. And the
//! geometry that dominates a sign layout - circles, rounded corners,
//! filleted returns - is *exactly* circular, so an arc fit recovers the
//! original curve rather than approximating it.
//!
//! # Why this is not lossless, and why that is fine
//!
//! Rounding coordinates (see `save_svg::coordinate`) throws away translation
//! error and writes the number the geometry already had. This does not: it
//! replaces points with a curve that passes within `tolerance` of them. The
//! round trip is therefore import error + fit error, about 0.0002in at the
//! natural tolerance. A sign is cut to about 1/64in - 0.0156in, 78x larger -
//! so the fit is two orders of magnitude inside the tolerance of the
//! process it feeds. It is still a choice, which is why it is opt-in on
//! `Emit` and off by default.
//!
//! # What is deliberately not here
//!
//! Collinear-run merging. A run of points within `tolerance` of a straight
//! line is rejected by [`fit`] (see the sagitta test) and emitted as the
//! `L`s it already was. Collapsing it to one `L` is a different change with
//! a different failure mode - it moves *corners*, not curves - and belongs
//! in its own instruction if it is ever wanted.

use geo::Coord;

use std::f64::consts::PI;

/// Shortest run worth replacing. `A rx ry 0 0 s x y` costs roughly two and a
/// half `L x y`, so three segments is where an arc starts paying for itself.
const MIN_SPAN: usize = 3;

/// Longest turn one arc may cover: 120 degrees.
///
/// This is a numerical cap, not an aesthetic one, and it was measured. SVG
/// stores an arc by its endpoints and radius, so a consumer has to solve for
/// the centre: `h = sqrt(r^2 - (chord/2)^2)` along the chord's normal. As the
/// turn approaches 180 degrees the chord approaches `2r`, `h` approaches
/// zero, and `dh/dr = r/h` blows up - a half-degree of rounding in `r` throws
/// the centre a long way off. Emitting at four decimals on real artwork, a
/// run of exact semicircles came back **0.022in** out of place, 224x the
/// tolerance they were fitted to, while every arc that turned less was
/// inside it.
///
/// At 120 degrees `h` is `r/2` and the amplification is 2x, so coordinate
/// rounding stays coordinate rounding. The cost is that a full circle is
/// three arcs instead of two.
///
/// It also keeps SVG's `large-arc-flag` at 0 throughout, which is a second
/// class of mirrored-output bug that simply cannot arise now.
const MAX_TURN: f64 = 2.0 * PI / 3.0;

/// A circular arc that fits `points[start..=end]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arc {
    /// Index of the last point the arc covers. The caller resumes here.
    pub end: usize,
    pub radius: f64,
    /// SVG `sweep-flag`. True when the points run in the direction of
    /// increasing angle about the centre, which in SVG's y-down user space
    /// is what `sweep-flag="1"` means.
    pub sweep: bool,
}

/// What one candidate span turned out to be.
///
/// The three-way answer is the whole reason the fitter finds long arcs at
/// all. A gently curved run of four points is within `tolerance` of a
/// straight line, so it is not an arc - but eight points of the same curve
/// are, and a two-way yes/no answer stops at the first failure and never
/// looks. The first version of this did exactly that and recovered 6,460
/// arcs from a real layout where the fixed one recovers far more, because
/// every fillet wider than a few thousandths was being rejected at its
/// shortest span and then re-rejected one point later, forever.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fit {
    Arc(Arc),
    /// Circular, but flatter than `tolerance` across its chord. A longer
    /// span of the same curve may well qualify - keep looking.
    TooStraight,
    /// Not one arc: off the circle, doubling back, or past `MAX_TURN`.
    /// Nothing longer can be either, because a longer span contains this
    /// one.
    No,
}

/// Centre and radius of the circle through three points, or `None` when they
/// are collinear (the determinant is the doubled signed area of the
/// triangle, so a straight run divides by ~zero).
fn circle_through(a: Coord<f64>, b: Coord<f64>, c: Coord<f64>) -> Option<(Coord<f64>, f64)> {
    let d = 2.0 * (a.x * (b.y - c.y) + b.x * (c.y - a.y) + c.x * (a.y - b.y));
    if !d.is_finite() || d == 0.0 {
        return None;
    }
    let (a2, b2, c2) = (
        a.x * a.x + a.y * a.y,
        b.x * b.x + b.y * b.y,
        c.x * c.x + c.y * c.y,
    );
    let x = (a2 * (b.y - c.y) + b2 * (c.y - a.y) + c2 * (a.y - b.y)) / d;
    let y = (a2 * (c.x - b.x) + b2 * (a.x - c.x) + c2 * (b.x - a.x)) / d;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let centre = Coord { x, y };
    let radius = (a.x - x).hypot(a.y - y);
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    Some((centre, radius))
}

/// Tests one candidate: does a single arc carry `points[start..=end]` to
/// within `tolerance`?
///
/// The circle is taken through the two ends and the middle point rather than
/// least-squares fitted, because the run came off a smooth curve and three
/// well-spread samples of one pin it down. Least squares would fit a
/// slightly better circle to a run that is *not* an arc, which is the
/// opposite of what is wanted here - a bad run should fail, not be
/// accommodated.
///
/// Four things have to hold, and each rules out a specific wrong answer:
///
/// 1. every point within `tolerance` of the circle - the fit itself;
/// 2. the angle about the centre moves in one direction only, so a run that
///    doubles back is not read as an arc through the same region twice;
/// 3. the total turn is at most `MAX_TURN`, which is what keeps the centre
///    a consumer solves for from drifting (see `MAX_TURN`);
/// 4. the arc bulges further from its chord than `tolerance` (the sagitta
///    test), so a straight run is not emitted as an arc of enormous radius.
///    That case is geometrically fine and numerically awful: the renderer
///    and the CAM post each re-solve for a centre a long way off-page.
fn check(points: &[Coord<f64>], start: usize, end: usize, tolerance: f64) -> Fit {
    if end < start + MIN_SPAN || end >= points.len() {
        return Fit::No;
    }
    let middle = start + (end - start) / 2;
    let Some((centre, radius)) = circle_through(points[start], points[middle], points[end]) else {
        // Collinear through the three samples. Over a longer span the ends
        // pull apart and a real curve stops looking straight, so this is
        // "not yet", not "no".
        return Fit::TooStraight;
    };

    let angle = |p: Coord<f64>| (p.y - centre.y).atan2(p.x - centre.x);
    let mut previous = angle(points[start]);
    let mut direction = 0.0f64;
    let mut turn = 0.0f64;

    for point in &points[start..=end] {
        if ((point.x - centre.x).hypot(point.y - centre.y) - radius).abs() > tolerance {
            return Fit::No;
        }
    }

    for point in &points[start + 1..=end] {
        let current = angle(*point);
        let mut step = current - previous;
        // Shortest way round. Consecutive samples of a tessellated curve are
        // a fraction of a degree apart, so a step near +-PI is wrap, not a
        // half-turn between two points.
        while step > PI {
            step -= 2.0 * PI;
        }
        while step < -PI {
            step += 2.0 * PI;
        }
        previous = current;
        if step == 0.0 {
            // A duplicated point. Carries no direction either way.
            continue;
        }
        if direction == 0.0 {
            direction = step.signum();
        } else if step.signum() != direction {
            return Fit::No;
        }
        turn += step;
        if turn.abs() > MAX_TURN {
            return Fit::No;
        }
    }
    if direction == 0.0 {
        return Fit::TooStraight;
    }

    // r * (1 - cos(half the turn)) is how far the arc stands off its chord.
    if radius * (1.0 - (turn / 2.0).abs().cos()) <= tolerance {
        return Fit::TooStraight;
    }

    Fit::Arc(Arc {
        end,
        radius,
        sweep: direction > 0.0,
    })
}

/// The longest arc starting at `points[start]`, or `None` if the run there
/// is not an arc.
///
/// Doubling, then a binary search over the gap, rather than extending one
/// point at a time: each candidate costs a full re-walk of the run, so
/// stepping is quadratic in the arc's length and a large tessellated circle
/// is thousands of points long. Doubling makes it O(n log n) over a ring.
///
/// The search assumes that if a run of length n is not an arc then nothing
/// longer is, which is not strictly true - the circle is refitted at each
/// candidate, so validity can in principle flicker. It costs only
/// optimality, never correctness: whatever comes back was checked over its
/// whole span by [`check`].
pub fn fit(points: &[Coord<f64>], start: usize, tolerance: f64) -> Option<Arc> {
    let last = points.len().checked_sub(1)?;
    if start + MIN_SPAN > last {
        return None;
    }

    // Double until the run stops being one arc, keeping the longest span
    // that was. `TooStraight` is not a stopping condition (see [`Fit`]);
    // `No` is, because every longer span contains the span that failed.
    let mut best: Option<Arc> = None;
    let mut span = MIN_SPAN;
    let mut refused = last + 1;
    loop {
        let end = start + span;
        if end > last {
            break;
        }
        match check(points, start, end, tolerance) {
            Fit::Arc(arc) => {
                best = Some(arc);
                if end == last {
                    return best;
                }
            }
            Fit::TooStraight => {}
            Fit::No => {
                refused = end;
                break;
            }
        }
        span *= 2;
    }

    // Doubling overshoots. Walk back down for the longest span that is still
    // one arc, between the longest known good and the first refusal.
    let mut low = best.map_or(start + MIN_SPAN - 1, |arc| arc.end);
    let mut high = refused;
    while high > low + 1 {
        let middle = low + (high - low) / 2;
        match check(points, start, middle, tolerance) {
            Fit::Arc(arc) => {
                best = Some(arc);
                low = middle;
            }
            // Either way the answer for this span is "not here": too
            // straight means look further out, which is what raising `low`
            // does, and `No` means come further in.
            Fit::TooStraight => low = middle,
            Fit::No => high = middle,
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Points on a circle, the way tessellation leaves them.
    fn sampled(centre: (f64, f64), radius: f64, from: f64, to: f64, count: usize) -> Vec<Coord<f64>> {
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

    #[test]
    fn recovers_a_circle_the_tessellator_destroyed() {
        let points = sampled((0.0, 0.0), 1.0, 0.0, PI / 2.0, 40);
        let arc = fit(&points, 0, 0.0001).expect("a quarter circle is an arc");
        assert_eq!(arc.end, points.len() - 1, "should swallow the whole run");
        assert!((arc.radius - 1.0).abs() < 1e-9, "radius {}", arc.radius);
        assert!(arc.sweep, "angle increases, so sweep-flag is 1");
    }

    #[test]
    fn direction_sets_the_sweep_flag() {
        let forward = sampled((0.0, 0.0), 2.0, 0.0, 1.0, 20);
        let backward: Vec<_> = forward.iter().rev().copied().collect();
        assert!(fit(&forward, 0, 0.0001).unwrap().sweep);
        assert!(!fit(&backward, 0, 0.0001).unwrap().sweep);
    }

    #[test]
    fn a_straight_run_is_not_an_arc() {
        let points: Vec<_> = (0..=20)
            .map(|i| Coord {
                x: i as f64 * 0.1,
                y: 0.0,
            })
            .collect();
        assert_eq!(fit(&points, 0, 0.0001), None);
    }

    /// The sagitta test, specifically: these points *are* on a circle, so
    /// the fit succeeds and the radius is honest - but even over the whole
    /// run the bulge is 0.0000625in, below tolerance. That is a straight
    /// line as far as anything downstream is concerned and should not become
    /// an `A` with a 500in radius.
    #[test]
    fn a_run_within_tolerance_of_its_chord_stays_lines() {
        let points = sampled((0.0, -500.0), 500.0, PI / 2.0 - 0.0005, PI / 2.0 + 0.0005, 20);
        // Sanity: the points really are circular, so only the sagitta test
        // can be what rejects them.
        let (_, radius) = circle_through(points[0], points[10], points[20]).unwrap();
        assert!((radius - 500.0).abs() < 1e-6, "radius {radius}");
        assert_eq!(fit(&points, 0, 0.0001), None);
    }

    /// The regression the three-way [`Fit`] exists for. Four points of this
    /// curve are within tolerance of their chord, so a yes/no fitter rejects
    /// the span and moves on one point - forever. The whole run bulges well
    /// past tolerance and is plainly one arc.
    #[test]
    fn a_gentle_curve_is_found_even_though_its_short_spans_are_straight() {
        let points = sampled((0.0, -50.0), 50.0, PI / 2.0 - 0.05, PI / 2.0 + 0.05, 200);
        assert_eq!(
            check(&points, 0, MIN_SPAN, 0.0001),
            Fit::TooStraight,
            "the shortest span should read as straight, or this proves nothing"
        );
        let arc = fit(&points, 0, 0.0001).expect("the whole run is an arc");
        assert_eq!(arc.end, points.len() - 1);
        assert!((arc.radius - 50.0).abs() < 1e-6, "radius {}", arc.radius);
    }

    #[test]
    fn a_corner_stops_the_arc() {
        // Quarter circle, then a straight tail away from it.
        let mut points = sampled((0.0, 0.0), 1.0, 0.0, PI / 2.0, 40);
        let corner = points.len() - 1;
        for i in 1..=10 {
            points.push(Coord {
                x: points[corner].x + i as f64 * 0.05,
                y: points[corner].y,
            });
        }
        let arc = fit(&points, 0, 0.0001).unwrap();
        assert_eq!(arc.end, corner, "the arc must end at the corner");
    }

    #[test]
    fn a_full_circle_is_split_rather_than_flagged_large() {
        let points = sampled((1.0, 1.0), 0.5, 0.0, 2.0 * PI, 180);
        let mut at = 0;
        let mut arcs = 0;
        while let Some(arc) = fit(&points, at, 0.0001) {
            assert!(arc.end > at, "no progress at {at}");
            at = arc.end;
            arcs += 1;
        }
        // Three at the cap, or four when the accumulated turn lands a few
        // ULPs over 120 degrees and the last segment is shed. Either is
        // right; two would mean the cap is not holding.
        assert!((3..=4).contains(&arcs), "a circle came back as {arcs} arc(s)");
        assert_eq!(at, points.len() - 1, "the ring should be fully covered");
    }

    /// `MAX_TURN` exists for this: the fitter must never hand out an arc
    /// whose chord is near its diameter, because the centre a consumer
    /// solves for is then wildly sensitive to the rounding in the radius.
    #[test]
    fn no_arc_comes_back_close_to_a_semicircle() {
        let points = sampled((3.0, -2.0), 1.75, 0.0, 2.0 * PI, 400);
        let mut at = 0;
        while let Some(arc) = fit(&points, at, 0.0001) {
            let chord = (points[arc.end].x - points[at].x).hypot(points[arc.end].y - points[at].y);
            assert!(
                chord / (2.0 * arc.radius) < 0.95,
                "chord is {:.4} of the diameter",
                chord / (2.0 * arc.radius)
            );
            at = arc.end;
        }
    }

    #[test]
    fn a_run_that_doubles_back_is_rejected() {
        // Out along an arc and back over itself: every point is on the
        // circle, so only the one-direction test can catch it.
        let out = sampled((0.0, 0.0), 1.0, 0.0, 0.8, 20);
        let mut points = out.clone();
        points.extend(out.iter().rev().skip(1).copied());
        let arc = fit(&points, 0, 0.0001).unwrap();
        assert!(
            arc.end <= out.len() - 1,
            "arc ran past the turnaround to {}",
            arc.end
        );
    }

    #[test]
    fn too_few_points_to_be_worth_an_arc() {
        let points = sampled((0.0, 0.0), 1.0, 0.0, 0.3, 2);
        assert_eq!(fit(&points, 0, 0.0001), None);
    }

    #[test]
    fn noise_above_tolerance_is_not_an_arc() {
        let mut points = sampled((0.0, 0.0), 1.0, 0.0, PI / 2.0, 40);
        points[7].x += 0.01;
        points[7].y += 0.01;
        let fitted = fit(&points, 0, 0.0001);
        assert!(
            fitted.map_or(true, |arc| arc.end < 7),
            "an arc must not be fitted across a point 0.014in off it"
        );
    }

    #[test]
    fn every_point_of_an_accepted_arc_is_within_tolerance() {
        // The guarantee the whole feature rests on, over a tessellated
        // rounded corner rather than an exact circle.
        let tolerance = 0.0001;
        let points: Vec<_> = sampled((0.0, 0.0), 0.25, 0.0, PI / 2.0, 30)
            .into_iter()
            .map(|p| Coord {
                // Snap to the 0.0001in grid, as Clipper leaves it.
                x: (p.x * 10_000.0).round() / 10_000.0,
                y: (p.y * 10_000.0).round() / 10_000.0,
            })
            .collect();
        let arc = fit(&points, 0, tolerance).expect("a snapped arc is still an arc");
        let (centre, radius) = circle_through(points[0], points[arc.end / 2], points[arc.end])
            .expect("the accepted fit has a centre");
        for point in &points[0..=arc.end] {
            let off = ((point.x - centre.x).hypot(point.y - centre.y) - radius).abs();
            assert!(off <= tolerance, "point {point:?} is {off} off the arc");
        }
    }
}
