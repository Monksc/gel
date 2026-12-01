//! The closed-form kern solve.
//!
//! [`min_travel`] answers the one question kerning asks over and over: *how
//! far along one axis must this shape travel before it is `space` clear of
//! the shape before it?*
//!
//! [`super::kern_group`]'s original answer is to walk there - step out by a
//! little over the shortfall until the gap is wide enough, then binary
//! search the travel back down to undo the overshoot. That is 20-odd
//! polygon-to-polygon distance calls per pair, each of which is itself a
//! pass over every edge pair. This module answers the same question in one
//! pass over the edge pairs, with no iteration and no tolerance to tune.
//!
//! # Why a closed form exists
//!
//! Distance between two convex sets is a convex function of the translation
//! between them: `dist(X, Y + v) == dist(v, X - Y)`, and distance from a
//! point to a convex set is convex in the point. A segment is convex. So for
//! any one edge of A against any one edge of B, the travels that leave them
//! closer than `space` form **one interval** - never two - and that interval
//! has a closed form.
//!
//! A letter is not convex, but its outline is a union of edges, so the
//! travels its outline forbids are the union of its edge pairs' intervals.
//! Sort those intervals, sweep from zero, and the first travel that no
//! interval covers is the exact answer.
//!
//! # What a pair forbids
//!
//! Two segments are closer than `r` when an endpoint of one is within `r` of
//! the other, or when they cross. Each of those is solved directly:
//!
//! * endpoint against segment: a moving point against a fixed capsule, which
//!   is a quadratic for each rounded end and a pair of linear bands for the
//!   side.
//! * crossing: the 2x2 solve for the intersection parameters is affine in
//!   the travel, so "both parameters land in [0, 1]" is two linear bands.
//!
//! Crossing has to be there on its own. Two long segments can cross at their
//! middles with every endpoint inches away from the other segment, so no
//! endpoint test sees it - and that is exactly the case that matters here,
//! because copy drawn too tight arrives already welded together.

use geo::{BoundingRect, Coord, Distance, Euclidean, Polygon, Translate};

/// `cross(p, q)`, the z of the 3D cross product.
#[inline]
fn cross(p: Coord, q: Coord) -> f64 {
    p.x * q.y - p.y * q.x
}

#[inline]
fn dot(p: Coord, q: Coord) -> f64 {
    p.x * q.x + p.y * q.y
}

/// A run of travels, which may be unbounded at either end. `None` is empty.
type Run = Option<(f64, f64)>;

/// `{t : lo <= a + b*t <= hi}`.
///
/// `b` of zero is not a degenerate case to skip: it means the quantity does
/// not depend on the travel at all, so the band is either every travel or
/// none of them, and answering "none" would drop a real constraint.
#[inline]
fn band(a: f64, b: f64, lo: f64, hi: f64) -> Run {
    if b.abs() < 1e-15 {
        if a >= lo && a <= hi {
            Some((f64::NEG_INFINITY, f64::INFINITY))
        } else {
            None
        }
    } else {
        let t0 = (lo - a) / b;
        let t1 = (hi - a) / b;
        Some(if t0 <= t1 { (t0, t1) } else { (t1, t0) })
    }
}

#[inline]
fn meet(a: Run, b: Run) -> Run {
    let (a0, a1) = a?;
    let (b0, b1) = b?;
    let lo = a0.max(b0);
    let hi = a1.min(b1);
    (lo <= hi).then_some((lo, hi))
}

/// Widen `acc` to cover `x` as well.
///
/// This takes the hull, not a true union, which is right here only because
/// the set being built up - the travels at which one edge pair is too close -
/// is known to be a single interval. Its parts are allowed to have gaps
/// between them; the whole does not.
#[inline]
fn widen(acc: &mut Run, x: Run) {
    if let Some((lo, hi)) = x {
        *acc = Some(match *acc {
            Some((a, b)) => (a.min(lo), b.max(hi)),
            None => (lo, hi),
        });
    }
}

/// Travels at which the moving point `p + t*d` lies within `r` of the fixed
/// segment `[q1, q2]`. `d` must be a unit vector.
fn point_near_segment(p: Coord, d: Coord, q1: Coord, q2: Coord, r: f64) -> Run {
    let mut out: Run = None;

    // The two rounded ends: |u + t*d| <= r, and |d| == 1, so
    // t^2 + 2*(u.d)*t + (|u|^2 - r^2) <= 0.
    for end in [q1, q2] {
        let u = p - end;
        let b = dot(u, d);
        let disc = b * b - dot(u, u) + r * r;
        if disc >= 0.0 {
            let root = disc.sqrt();
            widen(&mut out, Some((-b - root, -b + root)));
        }
    }

    // The flat side: within `r` of the infinite line, and projecting onto
    // the segment rather than past either end.
    let v = q2 - q1;
    let len_sq = dot(v, v);
    if len_sq > 0.0 {
        let len = len_sq.sqrt();
        let u = p - q1;
        let side = band(cross(u, v), cross(d, v), -r * len, r * len);
        let along = band(dot(u, v), dot(d, v), 0.0, len_sq);
        widen(&mut out, meet(side, along));
    }

    out
}

/// Travels at which the fixed segment `[a1, a2]` and the moving segment
/// `[b1 + t*d, b2 + t*d]` actually cross.
///
/// Parallel pairs return nothing. That is not a gap: segments that are
/// parallel and touching have an endpoint of one lying on the other, which
/// [`point_near_segment`] already reports.
fn segments_cross(a1: Coord, a2: Coord, b1: Coord, b2: Coord, d: Coord) -> Run {
    let e = a2 - a1;
    let f = b2 - b1;
    let g = b1 - a1;

    let det = -cross(e, f);
    if det.abs() < 1e-15 {
        return None;
    }

    // Cramer's rule on `s*e - u*f == g + t*d`. Both numerators are affine in
    // the travel, so each parameter sweeps a line as the shape moves.
    let s = band(cross(f, g) / det, cross(f, d) / det, 0.0, 1.0);
    let u = band(cross(e, g) / det, cross(e, d) / det, 0.0, 1.0);
    meet(s, u)
}

/// Every edge of a polygon, outline and counters alike.
fn edges(p: &Polygon) -> impl Iterator<Item = (Coord, Coord)> + '_ {
    std::iter::once(p.exterior())
        .chain(p.interiors())
        .flat_map(|ring| ring.lines().map(|l| (l.start, l.end)))
}

/// The smallest travel `t >= 0` along `d` at which `moving + t*d` is at
/// least `space` clear of `fixed`.
///
/// `d` is one of the two axis directions. Returns `0.0` when the pair is
/// already clear - and when the two are so far apart that nothing was in the
/// way, which is the same answer.
///
/// The target clearance is padded by a relative hair before solving. The
/// exact answer puts the pair at a tangency, where `space` is met to the
/// last bit and rounding could leave it a hair short of the `>= space` test
/// the caller applies. The pad costs about one part in a billion of the gap,
/// which is five orders of magnitude below the grid the result is written
/// out on.
pub fn min_travel(fixed: &Polygon, moving: &Polygon, d: Coord, space: f64) -> f64 {
    let target = space * (1.0 + 1e-9) + 1e-12;

    let (Some(fixed_box), Some(moving_box)) = (fixed.bounding_rect(), moving.bounding_rect())
    else {
        return 0.0;
    };

    // Moving until the bounding boxes are `space` apart along the travel
    // axis always clears, because separation along one axis is a lower bound
    // on the distance. So the answer is never past this, which both bounds
    // the sweep and prunes most edge pairs before any arithmetic.
    let limit = if d.x != 0.0 {
        fixed_box.max().x + target - moving_box.min().x
    } else {
        fixed_box.max().y + target - moving_box.min().y
    };
    if limit <= 0.0 {
        return 0.0;
    }

    let horizontal = d.x != 0.0;
    let mut blocked: Vec<(f64, f64)> = Vec::new();

    for (a1, a2) in edges(fixed) {
        let (ax0, ax1) = minmax(a1.x, a2.x);
        let (ay0, ay1) = minmax(a1.y, a2.y);

        for (b1, b2) in edges(moving) {
            let (bx0, bx1) = minmax(b1.x, b2.x);
            let (by0, by1) = minmax(b1.y, b2.y);

            // Across the travel axis nothing moves, so a pair whose extents
            // there are already more than `space` apart can never be close,
            // at any travel.
            if horizontal {
                if by0 - target > ay1 || ay0 - target > by1 {
                    continue;
                }
            } else if bx0 - target > ax1 || ax0 - target > bx1 {
                continue;
            }

            // Along it, the pair can only be close while their extents
            // overlap, which pins the travels worth testing to one window.
            let (lo, hi) = if horizontal {
                (ax0 - bx1 - target, ax1 - bx0 + target)
            } else {
                (ay0 - by1 - target, ay1 - by0 + target)
            };
            if hi < 0.0 || lo > limit {
                continue;
            }

            let mut run: Run = None;
            widen(&mut run, point_near_segment(a1, -d, b1, b2, target));
            widen(&mut run, point_near_segment(a2, -d, b1, b2, target));
            widen(&mut run, point_near_segment(b1, d, a1, a2, target));
            widen(&mut run, point_near_segment(b2, d, a1, a2, target));
            widen(&mut run, segments_cross(a1, a2, b1, b2, d));

            if let Some((lo, hi)) = run {
                let lo = lo.max(0.0);
                let hi = hi.min(limit);
                if lo <= hi {
                    blocked.push((lo, hi));
                }
            }
        }
    }

    blocked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut t = 0.0;
    for (lo, hi) in blocked {
        if lo > t {
            break;
        }
        if hi > t {
            t = hi;
        }
    }

    t.min(limit)
}

/// [`min_travel`], checked against the distance call the stepping solver
/// uses, and falling back to the bounding-box travel if it ever disagrees.
///
/// One distance call against the twenty-odd the stepping solver makes. It
/// buys the same guarantee the stepping solver gets for free from testing
/// every position it tries: that the pair really is `space` apart when this
/// returns. The closed form is only as good as its assumption that the two
/// outlines describe the shapes - a polygon wholly inside another has no
/// crossing and no near endpoints, and would be called clear.
pub fn min_travel_checked(fixed: &Polygon, moving: &Polygon, d: Coord, space: f64) -> f64 {
    let t = min_travel(fixed, moving, d, space);

    let moved = moving.translate(t * d.x, t * d.y);
    if Euclidean.distance(fixed, &moved) >= space {
        return t;
    }

    let (Some(fixed_box), Some(moving_box)) = (fixed.bounding_rect(), moving.bounding_rect())
    else {
        return t;
    };
    let fallback = if d.x != 0.0 {
        fixed_box.max().x + space - moving_box.min().x
    } else {
        fixed_box.max().y + space - moving_box.min().y
    };
    fallback.max(t).max(0.0)
}

#[inline]
fn minmax(a: f64, b: f64) -> (f64, f64) {
    if a <= b { (a, b) } else { (b, a) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::LineString;

    const RIGHT: Coord = Coord { x: 1.0, y: 0.0 };

    fn poly(points: &[(f64, f64)]) -> Polygon {
        let mut ring: Vec<(f64, f64)> = points.to_vec();
        ring.push(points[0]);
        Polygon::new(LineString::from(ring), vec![])
    }

    fn gap(a: &Polygon, b: &Polygon, t: f64) -> f64 {
        Euclidean.distance(a, &b.translate(t, 0.0))
    }

    /// The answer has to be *the* answer: far enough, and not one step
    /// further. Minimality is the half that a stepping solver cannot prove
    /// about itself, so it is checked here by backing off a hair and
    /// confirming that the pair is too close again.
    fn assert_exact(a: &Polygon, b: &Polygon, space: f64) -> f64 {
        let t = min_travel(a, b, RIGHT, space);
        assert!(t >= 0.0, "travel went backwards: {t}");
        assert!(
            gap(a, b, t) >= space,
            "solved travel {t} leaves a gap of {} against {space}",
            gap(a, b, t)
        );
        if t > 1e-9 {
            let back = t - (t * 1e-6).max(1e-9);
            assert!(
                gap(a, b, back) < space,
                "travel {t} was further than needed: {back} already clears"
            );
        }
        t
    }

    /// Two boxes: the gap runs straight along the travel, so the answer is
    /// the shortfall itself and nothing clever is happening yet.
    #[test]
    fn a_square_pair_moves_by_the_shortfall() {
        let a = poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        let b = poly(&[(1.01, 0.0), (2.01, 0.0), (2.01, 1.0), (1.01, 1.0)]);

        let t = assert_exact(&a, &b, 0.125);
        assert!((t - 0.115).abs() < 1e-9, "expected 0.115, got {t}");
    }

    /// The case the stepping solver has to iterate for: the closest pair of
    /// features is diagonal, so travelling sideways opens the gap by less
    /// than it travels and one step by the shortfall never gets there. An A
    /// against a V, roughly.
    #[test]
    fn a_diagonal_pair_needs_more_than_the_shortfall() {
        let a = poly(&[(0.0, 0.0), (0.6, 0.0), (0.3, 1.0)]);
        let b = poly(&[(0.35, 1.0), (0.95, 1.0), (0.65, 0.0)]);

        let space = 0.08;
        let before = Euclidean.distance(&a, &b);
        assert!(before < space, "the pair should start too close: {before}");

        let t = assert_exact(&a, &b, space);
        assert!(
            t > space - before,
            "a diagonal gap must cost more travel than the shortfall: \
             travelled {t}, shortfall {}",
            space - before
        );
    }

    /// Copy drawn too tight arrives welded: the outlines cross, every
    /// endpoint is far from the other outline, and only the crossing test
    /// sees it. Without that test this pair reads as already clear.
    #[test]
    fn an_overlapping_pair_is_pushed_apart() {
        let a = poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        let b = poly(&[(0.5, 0.4), (1.5, 0.4), (1.5, 0.6), (0.5, 0.6)]);
        assert_eq!(Euclidean.distance(&a, &b), 0.0, "they should start welded");

        let t = assert_exact(&a, &b, 0.02);
        assert!((t - 0.52).abs() < 1e-6, "expected 0.52, got {t}");
    }

    /// A letter with an overhang - a T - and a tall letter that starts
    /// tucked under the arm. Sideways travel does not open the gap to the
    /// arm at all: it stays at the drawn 0.02 for the whole length of the
    /// arm, and only starts growing once the letter is clear of its end.
    ///
    /// This is the case the stepping solver crawls through. Its step is
    /// sized off the shortfall, which here is 0.03 and never shrinks, so it
    /// inches out 0.033 at a time and needs nearly thirty distance calls to
    /// travel the 0.93 the closed form reads straight off.
    #[test]
    fn an_overhang_costs_far_more_travel_than_the_shortfall() {
        // Stem up the left, arm along the top.
        let tee = poly(&[
            (0.0, 0.0),
            (0.1, 0.0),
            (0.1, 0.9),
            (1.0, 0.9),
            (1.0, 1.0),
            (0.0, 1.0),
        ]);
        let under_the_arm = poly(&[(0.12, 0.0), (0.32, 0.0), (0.32, 0.88), (0.12, 0.88)]);

        let space = 0.05;
        let shortfall = space - Euclidean.distance(&tee, &under_the_arm);
        assert!((shortfall - 0.03).abs() < 1e-9, "shortfall was {shortfall}");

        let t = assert_exact(&tee, &under_the_arm, space);

        // Clear of the arm's end at (1.0, 0.9), where the 0.02 the letter
        // sits below the arm is all the vertical room there is.
        let want = 1.0 + (space * space - 0.02f64 * 0.02).sqrt() - 0.12;
        assert!((t - want).abs() < 1e-9, "expected {want}, got {t}");
        assert!(
            t > 30.0 * shortfall,
            "the travel should dwarf the shortfall: {t} against {shortfall}"
        );
    }

    /// A counter travels with its letter, so a shape with a hole must not
    /// have its hole read as somewhere the next letter may sit.
    #[test]
    fn a_counter_does_not_make_room() {
        let ring = Polygon::new(
            LineString::from(vec![
                (0.0, 0.0),
                (1.0, 0.0),
                (1.0, 1.0),
                (0.0, 1.0),
                (0.0, 0.0),
            ]),
            vec![LineString::from(vec![
                (0.25, 0.25),
                (0.75, 0.25),
                (0.75, 0.75),
                (0.25, 0.75),
                (0.25, 0.25),
            ])],
        );
        let b = poly(&[(1.0, 0.4), (1.4, 0.4), (1.4, 0.6), (1.0, 0.6)]);

        let t = assert_exact(&ring, &b, 0.05);
        assert!((t - 0.05).abs() < 1e-9, "expected 0.05, got {t}");
    }

    /// Vertical lines kern too - the stacked-copy case - and the solver is
    /// told the axis rather than assuming one.
    #[test]
    fn it_solves_the_vertical_axis_as_well() {
        let up = Coord { x: 0.0, y: 1.0 };
        let a = poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        let b = poly(&[(0.0, 1.01), (1.0, 1.01), (1.0, 2.01), (0.0, 2.01)]);

        let t = min_travel(&a, &b, up, 0.125);
        assert!((t - 0.115).abs() < 1e-9, "expected 0.115, got {t}");
    }

    /// A pair that is already clear is left alone. Kerning opens tight
    /// copy; it does not re-space copy that is fine.
    #[test]
    fn a_clear_pair_asks_for_no_travel() {
        let a = poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        let b = poly(&[(3.0, 0.0), (4.0, 0.0), (4.0, 1.0), (3.0, 1.0)]);

        assert_eq!(min_travel(&a, &b, RIGHT, 0.125), 0.0);
    }

    /// The two solvers have to agree on arbitrary copy, not just on the
    /// shapes chosen to show a point. This builds pseudo-random blobby
    /// pairs, solves each both ways, and holds the closed form to being at
    /// least as tight as the search while still clearing the space.
    #[test]
    fn it_agrees_with_the_stepping_solver_on_random_pairs() {
        // A small LCG, so the cases are fixed and a failure is reproducible.
        let mut seed: u64 = 0x5eed_1234_9abc_def0;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f64) / ((1u64 << 31) as f64)
        };

        let space = 0.03;

        for case in 0..200 {
            let blob = |next: &mut dyn FnMut() -> f64, x: f64| {
                let n = 5 + (next() * 7.0) as usize;
                let points: Vec<(f64, f64)> = (0..n)
                    .map(|k| {
                        let a = std::f64::consts::TAU * (k as f64) / (n as f64);
                        let r = 0.3 + 0.5 * next();
                        (x + r * a.cos(), r * a.sin())
                    })
                    .collect();
                poly(&points)
            };

            let a = blob(&mut next, 0.0);
            let x = 0.9 + 0.4 * next();
            let b = blob(&mut next, x);

            let exact = min_travel(&a, &b, RIGHT, space);

            // The stepping solver, run here directly on the same pair.
            let mut probe = b.clone();
            let mut distance = Euclidean.distance(&a, &probe);
            let mut travelled = 0.0;
            while distance < space && travelled < 10.0 {
                let step = 1.1 * (space - distance) + 1e-6;
                probe.translate_mut(step, 0.0);
                travelled += step;
                distance = Euclidean.distance(&a, &probe);
            }

            assert!(
                gap(&a, &b, exact) >= space,
                "case {case}: closed form left a gap of {} against {space}",
                gap(&a, &b, exact)
            );
            assert!(
                exact <= travelled + 1e-6,
                "case {case}: closed form travelled {exact}, further than the \
                 search's {travelled}"
            );
        }
    }
}
