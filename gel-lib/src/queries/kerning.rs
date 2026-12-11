use boa_engine::{Context, JsValue, Source, js_string, property::Attribute};
use geo::{
    BoundingRect, Centroid, Contains, Coord, Distance, Euclidean, MultiPolygon, Polygon, Translate,
};
use rstar::{AABB, RTreeObject};
use serde::{Deserialize, Serialize};

use crate::*;

struct Node<T> {
    point: geo::Point,
    value: T,
}

impl<T> RTreeObject for Node<T> {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        let p = self.point;
        AABB::from_point([p.x(), p.y()])
    }
}

/// The one thing that differs between [`Kerning`] and [`KerningExact`]:
/// how far to move a shape so it clears the one before it.
///
/// Internal, not part of a program. The choice is the instruction name, so
/// a program reads as what it does rather than as a flag on something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Solver {
    /// Walk out past the gap, then binary search the travel back down.
    /// Needs no geometry beyond a distance call, at twenty-odd of them per
    /// pair that moves.
    Search,
    /// Solve the travel in closed form from the edge pairs, in one pass.
    /// See [`crate::queries::kerning_exact`].
    Exact,
}

/// Open every line of copy inside a border until no two shapes on it are
/// closer than `space`, moving each shape and everything after it along
/// the line.
///
/// Finds the travel by walking it: step out past the gap, then binary
/// search back down. [`KerningExact`] takes the same fields and does the
/// same job, solving the travel outright instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kerning {
    pub set_group: String,
    pub get_group: String,
    pub set_inner_shapes: String,
    pub get_inner_shapes: String,
    pub borders_group: String,
    pub epsilon: String,
    pub space: String,
    pub respect_space: String,
}

/// [`Kerning`], with the travel solved in closed form rather than searched
/// for. Same fields, same result, measured at about twice the speed on copy
/// that actually needs opening.
///
/// The two are separate instructions rather than one with a switch because
/// the choice is not a setting to tune: it is which piece of geometry code
/// runs. `epsilon` is still read - the guard that puts a shape back in
/// front of its predecessor uses it - but nothing here converges, so it no
/// longer sets how close the answer gets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KerningExact {
    pub set_group: String,
    pub get_group: String,
    pub set_inner_shapes: String,
    pub get_inner_shapes: String,
    pub borders_group: String,
    pub epsilon: String,
    pub space: String,
    pub respect_space: String,
}

#[derive(Debug)]
enum Direction {
    Left,
    Top,
    Right,
    Bottom,
    Center,
}

/// Step-out and bisection bounds. Both are far past what real copy needs -
/// the step-out normally takes two or three passes, and 64 halvings is well
/// below f64 precision on any sign-sized travel - so hitting either means
/// something is wrong with the input, not with the budget.
const MAX_STEP_OUT: usize = 1000;
const MAX_BISECTIONS: usize = 64;

fn kern_group(
    shapes_to_kern: &mut Vec<Polygon>,
    epsilon: f64,
    space: f64,
    respect_space: &str,
    is_horizontal: bool,
    direction: Direction,
    solver: Solver,
    context: &mut Context,
) {
    let (dx, dy) = if is_horizontal {
        (1.0, 0.0)
    } else {
        (0.0, 1.0)
    };

    let Some(shapes_to_kern_border) = MultiPolygon::new(shapes_to_kern.clone()).bounding_rect()
    else {
        return;
    };

    for i in 1..shapes_to_kern.len() {
        // Make sure shapes_to_kern[i] is past shapes_to_kern[i-1]
        // Shipping can cause this ^
        let mut distances_kerened = 0.;
        if is_horizontal {
            let dx = shapes_to_kern[i].bounding_rect().unwrap().center().x
                - shapes_to_kern[i - 1].bounding_rect().unwrap().center().x
                - epsilon;
            if dx < 0.0 {
                shapes_to_kern[i].translate_mut(-dx, 0.0);
                distances_kerened += -dx;
            }
        } else {
            let dy = shapes_to_kern[i].bounding_rect().unwrap().center().y
                - shapes_to_kern[i - 1].bounding_rect().unwrap().center().y
                - epsilon;
            if dy < 0.0 {
                shapes_to_kern[i].translate_mut(0.0, -dy);
                distances_kerened += -dy;
            }
        }

        // kern two letters
        let distance = Euclidean.distance(&shapes_to_kern[i - 1], &shapes_to_kern[i]);
        if distance < space {
            match solver {
                // Solve the travel outright from the edge pairs. One
                // distance call, to check the answer, where the search
                // below makes one per position it tries.
                Solver::Exact => {
                    let travel = kerning_exact::min_travel_checked(
                        &shapes_to_kern[i - 1],
                        &shapes_to_kern[i],
                        Coord { x: dx, y: dy },
                        space,
                    );
                    if travel > 0.0 {
                        shapes_to_kern[i].translate_mut(travel * dx, travel * dy);
                        distances_kerened += travel;
                    }
                }
                Solver::Search => {
                    let mut distance = distance;
                    // Step out until the gap is at least `space`. Each step is a
                    // little over the shortfall, because moving along one axis does
                    // not open a diagonal gap by the same amount - the shortfall is
                    // a lower bound on the move needed, never an over-estimate.
                    //
                    // Bounded: `d` is at least `epsilon`, so this advances, but an
                    // `epsilon` of 0 and two shapes a hair apart could otherwise
                    // stall. A layout running in a Lambda should come back wrong
                    // rather than not come back.
                    let mut travelled = 0.0;
                    let mut steps = 0;
                    while distance < space && steps < MAX_STEP_OUT {
                        let d = 1.1 * (space - distance) + epsilon.max(f64::EPSILON);
                        shapes_to_kern[i].translate_mut(d * dx, d * dy);
                        travelled += d;
                        distances_kerened += d;
                        distance = Euclidean.distance(&shapes_to_kern[i - 1], &shapes_to_kern[i]);
                        steps += 1;
                    }

                    // Stepping out overshoots - by up to 10% of the last shortfall,
                    // and `respect_space` then pushes that overshoot into every
                    // letter after this one, so it accumulates along the line.
                    // Give it back: binary search the travel for the smallest move
                    // that still clears `space`.
                    //
                    // `low` is always a move known to be too small and `high` one
                    // known to be big enough (at `mid == travelled` the shape is
                    // where the step-out left it, and at 0 it is back where it
                    // started, too close). The invariant holds at every step, so
                    // the shape is always left standing at a `high`.
                    let mut low = 0.0;
                    let mut high = travelled;
                    for _ in 0..MAX_BISECTIONS {
                        if high - low <= epsilon {
                            break;
                        }
                        let mid = 0.5 * (low + high);
                        let back = travelled - mid;
                        let candidate = shapes_to_kern[i].translate(-back * dx, -back * dy);
                        if Euclidean.distance(&shapes_to_kern[i - 1], &candidate) >= space {
                            high = mid;
                        } else {
                            low = mid;
                        }
                    }
                    let back = travelled - high;
                    if back > 0.0 {
                        shapes_to_kern[i].translate_mut(-back * dx, -back * dy);
                        distances_kerened -= back;
                    }
                }
            }
        }

        // Check to see if we have to respect the distance for the rest of the letters
        if distances_kerened > 0. && i + 1 < shapes_to_kern.len() {
            context
                .register_global_property(js_string!("j"), i + 1, Attribute::all())
                .expect("property shouldn't exist");

            if let Ok(JsValue::Boolean(value)) = context.eval(Source::from_bytes(respect_space)) {
                if value {
                    for j in i + 1..shapes_to_kern.len() {
                        shapes_to_kern[j]
                            .translate_mut(distances_kerened * dx, distances_kerened * dy);
                    }
                }
            }
        }
    }

    let new_shapes_to_kern_border = MultiPolygon::new(shapes_to_kern.clone())
        .bounding_rect()
        .unwrap();

    // Properly Align. Dont need Top and Right as its correct by default
    match direction {
        Direction::Left => {
            for shape in shapes_to_kern {
                shape.translate_mut(
                    shapes_to_kern_border.max().x - new_shapes_to_kern_border.max().x,
                    0.,
                );
            }
        }
        Direction::Bottom => {
            for shape in shapes_to_kern {
                shape.translate_mut(
                    0.,
                    shapes_to_kern_border.max().y - new_shapes_to_kern_border.max().y,
                );
            }
        }
        Direction::Center => {
            let dx = dx * (shapes_to_kern_border.center().x - new_shapes_to_kern_border.center().x);
            let dy = dy * (shapes_to_kern_border.center().y - new_shapes_to_kern_border.center().y);
            for shape in shapes_to_kern {
                shape.translate_mut(dx, dy);
            }
        }
        _ => {}
    }
}

/// Everything either kerning instruction needs. One body serves both,
/// because the only thing that differs is which solver answers "how far?" -
/// the grouping into lines, the orientation and alignment work, and
/// carrying counters along with their letters are all the same job.
struct Settings<'a> {
    name: &'static str,
    set_group: &'a str,
    get_group: &'a str,
    set_inner_shapes: &'a str,
    get_inner_shapes: &'a str,
    borders_group: &'a str,
    epsilon: &'a str,
    space: &'a str,
    respect_space: &'a str,
    solver: Solver,
}

fn kern(settings: Settings, data: &mut Data) -> Result<(), String> {
    let get_group = resolve_template(
        data,
        settings.get_group,
        &format!("{}.get_group", settings.name),
    )?;
    let set_group = resolve_template(
        data,
        settings.set_group,
        &format!("{}.set_group", settings.name),
    )?;
    let borders_group = resolve_template(
        data,
        settings.borders_group,
        &format!("{}.borders_group", settings.name),
    )?;
    let get_inner_shapes = resolve_template(
        data,
        settings.get_inner_shapes,
        &format!("{}.get_inner_shapes", settings.name),
    )?;
    let set_inner_shapes = resolve_template(
        data,
        settings.set_inner_shapes,
        &format!("{}.set_inner_shapes", settings.name),
    )?;

    let mut space: f64 = 0.0;
    if let Ok(value) = data.context.eval(Source::from_bytes(settings.space)) {
        if let Ok(value) = value.to_f32(&mut data.context) {
            space = value as f64;
        }
    }

    let mut epsilon: f64 = 0.0;
    if let Ok(value) = data.context.eval(Source::from_bytes(settings.epsilon)) {
        if let Ok(value) = value.to_f32(&mut data.context) {
            epsilon = value as f64;
        }
    }

    let (kerned_group, borders_group, mut inner_shapes) = {
        let groups = data.groups.lock().unwrap();
        let Some(shapes_indexes) = groups.get(&get_group) else {
            return Err(format!("Could not find '{get_group}' in groups."));
        };
        let Some(borders_indexes) = groups.get(&borders_group) else {
            return Err(format!("Could not find '{}' in groups.", borders_group));
        };
        let Some(inner_shapes) = groups.get(&get_inner_shapes) else {
            return Err(format!("Could not find '{}' in groups.", get_inner_shapes));
        };
        (
            shapes_indexes.clone(),
            borders_indexes.clone(),
            inner_shapes
                .into_iter()
                .flatten()
                .copied()
                // A `BTreeSet`, not a `HashSet`: this set is iterated
                // at the end to write the untouched inner shapes out,
                // and `HashSet`'s order is seeded per process, so the
                // same program on the same drawing wrote its shapes in
                // a different order on every run. Same geometry, same
                // byte count, different file - which defeats comparing
                // two layout versions, caching a result, and telling a
                // real change from noise.
                .collect::<std::collections::BTreeSet<usize>>(),
        )
    };

    let shapes = { data.shapes.lock().unwrap().clone() };

    let mut new_group = Vec::new();

    let mut new_inner_shapes = Vec::new();

    let mut tree = rstar::RTree::bulk_load(
        kerned_group
            .iter()
            .enumerate()
            .filter_map(|(group_index, indexes)| {
                let mut new_shapes = Vec::new();

                for shape_index in indexes {
                    let shape = shapes[*shape_index].clone();
                    new_shapes.push(shape);
                }

                let Some(rect) = MultiPolygon::new(new_shapes.clone()).bounding_rect() else {
                    return None;
                };

                Some(Node {
                    point: rect.centroid(),
                    value: (group_index, new_shapes),
                })
            })
            .collect::<Vec<Node<(usize, Vec<Polygon>)>>>(),
    );

    for border in &borders_group {
        let Some(bounding_rect) = MultiPolygon::new(
            border
                .into_iter()
                .map(|index| shapes[*index].clone())
                .collect(),
        )
        .bounding_rect() else {
            continue;
        };

        let bbox = AABB::from_corners(
            [bounding_rect.min().x, bounding_rect.min().y],
            [bounding_rect.max().x, bounding_rect.max().y],
        );

        let mut inside: Vec<Node<(usize, Vec<Polygon>, geo::Rect, bool, Option<Direction>)>> = tree
            .drain_in_envelope(bbox)
            .filter_map(|node| {
                let Some(rect) = MultiPolygon::new(node.value.1.clone()).bounding_rect() else {
                    return None;
                };

                let Some(first) = node.value.1.first() else {
                    return None;
                };
                let Some(center) = first.centroid() else {
                    return None;
                };

                let mut min_x = center.x();
                let mut min_y = center.y();
                let mut max_x = center.x();
                let mut max_y = center.y();

                for polygon in &node.value.1 {
                    let Some(center) = polygon.centroid() else {
                        continue;
                    };

                    if min_x > center.x() {
                        min_x = center.x();
                    }
                    if min_y > center.y() {
                        min_y = center.y();
                    }

                    if max_x < center.x() {
                        max_x = center.x();
                    }
                    if max_y < center.y() {
                        max_y = center.y();
                    }
                }

                Some(Node {
                    point: node.point,
                    value: (
                        node.value.0,
                        node.value.1,
                        rect,
                        (max_x - min_x) >= (max_y - min_y),
                        None,
                    ),
                })
            })
            .collect();

        // Calculating Relative Orientation
        for i in 0..inside.len() {
            for j in (i + 1)..inside.len() {
                // Dont reupdate
                if inside[j].value.4.is_some() {
                    continue;
                }

                // Different orientations
                if inside[i].value.3 != inside[j].value.3 {
                    continue;
                }

                let is_horizontal = inside[i].value.3;

                if is_horizontal {
                    // Check for right
                    if (inside[i].value.2.min().x - inside[j].value.2.min().x).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Right);
                        inside[j].value.4 = Some(Direction::Right);
                        break;
                    }

                    // Check for center
                    if (inside[i].value.2.center().x - inside[j].value.2.center().x).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Center);
                        inside[j].value.4 = Some(Direction::Center);
                        break;
                    }

                    // Check for left
                    if (inside[i].value.2.max().x - inside[j].value.2.max().x).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Left);
                        inside[j].value.4 = Some(Direction::Left);
                        break;
                    }
                } else {
                    // Check for top
                    if (inside[i].value.2.min().y - inside[j].value.2.min().y).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Top);
                        inside[j].value.4 = Some(Direction::Top);
                        break;
                    }

                    // Check for center
                    if (inside[i].value.2.center().y - inside[j].value.2.center().y).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Center);
                        inside[j].value.4 = Some(Direction::Center);
                        break;
                    }

                    // Check for Bottom
                    if (inside[i].value.2.max().y - inside[j].value.2.max().y).abs() < 0.1 {
                        inside[i].value.4 = Some(Direction::Bottom);
                        inside[j].value.4 = Some(Direction::Bottom);
                        break;
                    }
                }
            }

            if inside[i].value.4.is_some() {
                continue;
            }

            if inside[i].value.3 {
                let l = inside[i].value.2.min().x - bounding_rect.min().x;
                let r = bounding_rect.max().x - inside[i].value.2.max().x;

                if (l - r).abs() < 0.1 {
                    inside[i].value.4 = Some(Direction::Center);
                } else if l > 2. * r {
                    inside[i].value.4 = Some(Direction::Left);
                } else if r > 1.1 * l || l - 0.5 < inside[i].value.2.height() {
                    inside[i].value.4 = Some(Direction::Right);
                } else {
                    inside[i].value.4 = Some(Direction::Center);
                }
            } else {
                let u = inside[i].value.2.min().y - bounding_rect.min().y;
                let b = bounding_rect.max().y - inside[i].value.2.max().y;

                if (b - u).abs() < 0.1 {
                    inside[i].value.4 = Some(Direction::Center);
                } else if b > 2. * u {
                    inside[i].value.4 = Some(Direction::Top);
                } else if u > 1.1 * b || b - 0.5 < inside[i].value.2.height() {
                    inside[i].value.4 = Some(Direction::Bottom);
                } else {
                    inside[i].value.4 = Some(Direction::Center);
                }
            }
        }

        for mut node in inside {
            data.context
                .register_global_property(js_string!("i"), node.value.0, Attribute::all())
                .expect("property shouldn't exist");

            if node.value.1.len() < 2 {
                continue;
            }
            let is_horizontal = node.value.3;
            if is_horizontal {
                node.value.1.sort_by(|l, r| {
                    l.bounding_rect()
                        .unwrap()
                        .min()
                        .x
                        .partial_cmp(&r.bounding_rect().unwrap().min().x)
                        .unwrap()
                });
            } else {
                node.value.1.sort_by(|l, r| {
                    l.bounding_rect()
                        .unwrap()
                        .min()
                        .y
                        .partial_cmp(&r.bounding_rect().unwrap().min().y)
                        .unwrap()
                });
            }

            let Some(direction) = node.value.4 else {
                continue;
            };

            let original_shapes_to_kern = node.value.1.clone();

            kern_group(
                &mut node.value.1,
                epsilon,
                space,
                settings.respect_space,
                node.value.3,
                direction,
                settings.solver,
                &mut data.context,
            );

            let mut new_inner_shapes_additions = Vec::new();
            'inner_shapes_loop: for inner_shape_index in &inner_shapes {
                let inner_shape_index = *inner_shape_index;
                for i in 0..original_shapes_to_kern.len() {
                    if original_shapes_to_kern[i].contains(&shapes[inner_shape_index]) {
                        let og_framme_mid =
                            original_shapes_to_kern[i].bounding_rect().unwrap().center();
                        let ke_framme_mid = node.value.1[i].bounding_rect().unwrap().center();

                        let dif = ke_framme_mid - og_framme_mid;
                        new_inner_shapes_additions.push((
                            inner_shape_index,
                            shapes[inner_shape_index].translate(dif.x, dif.y),
                        ));

                        continue 'inner_shapes_loop;
                    }
                }
            }

            for (index, shape) in new_inner_shapes_additions {
                inner_shapes.remove(&index);
                // A moved inner shape is the same shape, so its source
                // travels with it.
                new_inner_shapes.push((index, shape));
            }

            new_group.push((node.value.0, node.value.1));
        }
    }

    let mut shapes = data.shapes.lock().unwrap();
    let mut store = data.shape_data.lock().unwrap();
    store.resize(shapes.len(), serde_json::Map::new());

    let mut group_indexes = Vec::new();
    for (group_index, group) in new_group {
        let mut g_index = Vec::new();

        // Kerning arranges existing art, so the kerned shapes carry the data
        // of the group they came from. The group is merged rather than matched
        // shape by shape because `kern_group` sorts its shapes into reading
        // order first, which breaks any index-for-index pairing - so letters
        // of one colour keep it, and a group of mixed colours takes the first.
        let mut carried = serde_json::Map::new();
        for &src in kerned_group.get(group_index).into_iter().flatten() {
            let from = store.get(src).cloned().unwrap_or_default();
            crate::merge_shape_data(&mut carried, &from);
        }

        for polygon in group {
            g_index.push(shapes.len());
            shapes.push(polygon);
            store.push(carried.clone());
        }

        group_indexes.push(g_index);
    }

    // Inner shapes adds. These keep an exact source each, kerned or not.
    let mut inner_groups = Vec::new();
    let inner_iter = inner_shapes
        .into_iter()
        .map(|index| (index, shapes[index].clone()))
        .collect::<Vec<(usize, Polygon)>>()
        .into_iter()
        .chain(new_inner_shapes.into_iter());

    for (source, shape) in inner_iter {
        inner_groups.push(vec![shapes.len()]);
        shapes.push(shape);
        let carried = store.get(source).cloned().unwrap_or_default();
        store.push(carried);
    }

    let mut groups = data.groups.lock().unwrap();
    groups.insert(set_group, group_indexes);
    groups.insert(set_inner_shapes, inner_groups);

    Ok(())
}

impl Query for Kerning {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        kern(
            Settings {
                name: "Kerning",
                set_group: &self.set_group,
                get_group: &self.get_group,
                set_inner_shapes: &self.set_inner_shapes,
                get_inner_shapes: &self.get_inner_shapes,
                borders_group: &self.borders_group,
                epsilon: &self.epsilon,
                space: &self.space,
                respect_space: &self.respect_space,
                solver: Solver::Search,
            },
            data,
        )
    }
}

impl Query for KerningExact {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        kern(
            Settings {
                name: "KerningExact",
                set_group: &self.set_group,
                get_group: &self.get_group,
                set_inner_shapes: &self.set_inner_shapes,
                get_inner_shapes: &self.get_inner_shapes,
                borders_group: &self.borders_group,
                epsilon: &self.epsilon,
                space: &self.space,
                respect_space: &self.respect_space,
                solver: Solver::Exact,
            },
            data,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::LineString;

    /// Every case runs against both solvers. The exact solver is new;
    /// holding it to the same assertions as the one it may replace is
    /// the only thing that makes swapping them a decision about speed
    /// rather than a gamble.
    const BOTH: [Solver; 2] = [Solver::Search, Solver::Exact];

    /// An axis-aligned box, as a one-ring polygon.
    fn rect(x0: f64, x1: f64, y0: f64, y1: f64) -> Polygon {
        Polygon::new(
            LineString::from(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]),
            vec![],
        )
    }

    fn gap(a: &Polygon, b: &Polygon) -> f64 {
        Euclidean.distance(a, b)
    }

    /// The step-out loop moves by 1.1x the shortfall, so on its own it
    /// leaves the pair about 10% further apart than asked for - and
    /// `respect_space` then pushes that error into every letter after this
    /// one, so it accumulates along the line. The bisection exists to give
    /// it back.
    ///
    /// Numbers: a 0.01 gap against a 0.125 target steps out by
    /// 1.1 * 0.115 = 0.1265, landing at 0.1365 - 9.2% wide. This asserts
    /// the result is the gap that was asked for, not that one.
    #[test]
    fn kerning_lands_on_the_space_it_was_given() {
        for solver in BOTH {
            kerning_lands_on_the_space_it_was_given_with(solver);
        }
    }

    fn kerning_lands_on_the_space_it_was_given_with(solver: Solver) {
        let mut context = Context::default();
        let space = 0.125;
        let epsilon = 1e-6;

        let mut shapes = vec![rect(0.0, 1.0, 0.0, 1.0), rect(1.01, 2.01, 0.0, 1.0)];
        assert!(
            (gap(&shapes[0], &shapes[1]) - 0.01).abs() < 1e-9,
            "the pair starts too close"
        );

        kern_group(
            &mut shapes,
            epsilon,
            space,
            "false",
            true,
            Direction::Right,
            solver,
            &mut context,
        );

        let finished = gap(&shapes[0], &shapes[1]);
        assert!(
            finished >= space - epsilon,
            "kerning must never leave a pair closer than the space asked for: {finished}"
        );
        assert!(
            finished <= space + 1e-4,
            "kerning overshot: wanted {space}, got {finished}"
        );
    }

    /// A pair already far enough apart is left exactly where it was -
    /// kerning opens tight gaps, it does not re-space copy that is fine.
    #[test]
    fn a_wide_enough_pair_is_not_touched() {
        for solver in BOTH {
            a_wide_enough_pair_is_not_touched_with(solver);
        }
    }

    fn a_wide_enough_pair_is_not_touched_with(solver: Solver) {
        let mut context = Context::default();
        let before = rect(2.0, 3.0, 0.0, 1.0);
        let mut shapes = vec![rect(0.0, 1.0, 0.0, 1.0), before.clone()];

        kern_group(
            &mut shapes,
            1e-6,
            0.125,
            "false",
            true,
            Direction::Right,
            solver,
            &mut context,
        );

        assert_eq!(
            shapes[1], before,
            "a pair with room to spare should not move"
        );
    }

    /// Every letter after a kerned pair moves by the same amount when
    /// `respect_space` says so - Cedric's SHIFT rule, which moves the
    /// right-hand object "and everything after it on that line".
    #[test]
    fn respect_space_carries_the_shift_down_the_line() {
        for solver in BOTH {
            respect_space_carries_the_shift_down_the_line_with(solver);
        }
    }

    fn respect_space_carries_the_shift_down_the_line_with(solver: Solver) {
        let mut context = Context::default();
        let space = 0.125;

        let mut shapes = vec![
            rect(0.0, 1.0, 0.0, 1.0),
            rect(1.01, 2.01, 0.0, 1.0),
            rect(4.0, 5.0, 0.0, 1.0),
        ];

        kern_group(
            &mut shapes,
            1e-6,
            space,
            "true",
            true,
            Direction::Right,
            solver,
            &mut context,
        );

        let moved = shapes[1].bounding_rect().unwrap().min().x - 1.01;
        let third = shapes[2].bounding_rect().unwrap().min().x - 4.0;
        assert!(moved > 0.0, "the tight letter should have moved");
        assert!(
            (third - moved).abs() < 1e-6,
            "the letter after it should move by the same amount: {third} vs {moved}"
        );
    }
}
