use geo::{BoundingRect, Coord, Polygon, Rect};
use serde::{Deserialize, Serialize};

use crate::*;

/// Every slot of `get_group` whose bounding box sits inside one slot of
/// `of_group`, with the container itself left out.
///
/// ```json
/// {"Inside": {"get_group": "main", "of_group": "f",
///             "set_group": "inall-{n}", "tolerance": "0.01"}}
/// ```
///
/// Written because the 3DM layout programs ask this question in JavaScript,
/// once per shape, once per face - and per-shape JavaScript is the floor
/// that no amount of tuning gets under. On a 19 987-shape drawing that
/// containment `Filter` was ~70s of a 75s run; the same question in Rust is
/// a bounding-box compare at ~0.015us, and 101 calls of it cost 0.20s.
///
/// Once `Filter` stopped re-parsing its source per shape, the same job went
/// 9.1s with the filter and 2.7s with this - so the instruction is still
/// worth having, and for a reason that does not decay: a `Filter` pays for
/// the *length* of its source, a longer predicate costing more per shape,
/// while this costs the same whatever it is asked.
///
/// Beware of the measurement that is easy to take here. Timing two filter
/// bodies against each other times their parse cost as much as their work,
/// because the bodies are different lengths of source; that is how an
/// earlier version of this comment came to blame the ~9.4us on building the
/// frame object. Vary one thing.
///
/// Deliberately bounding boxes, not true geometric containment: it is what
/// the JavaScript it replaces compared, so a program swapping one for the
/// other gets the same groups out. Real containment would be a different
/// instruction, not a quietly different answer from this one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inside {
    pub get_group: String,
    pub set_group: String,
    /// The group holding the container.
    pub of_group: String,
    /// Which slot of `of_group` contains it. Defaults to the first.
    #[serde(default)]
    pub of_index: Index,
    /// Expression. How far outside the container a shape may still reach and
    /// count as inside, in drawing units - the artwork does not line up to
    /// the micron, and a face's own outline often sits a hair outside the
    /// box its parts were measured from. Defaults to 0.
    #[serde(default)]
    pub tolerance: Option<String>,
}

/// The box covering every one of these shapes, or `None` if none of them
/// has an extent.
fn slot_frame(shapes: &[Polygon], indexes: &[usize]) -> Option<Rect<f64>> {
    let mut total: Option<Rect<f64>> = None;
    for index in indexes {
        let Some(rect) = shapes.get(*index).and_then(|shape| shape.bounding_rect()) else {
            continue;
        };
        total = Some(match total {
            None => rect,
            Some(acc) => Rect::new(
                Coord {
                    x: acc.min().x.min(rect.min().x),
                    y: acc.min().y.min(rect.min().y),
                },
                Coord {
                    x: acc.max().x.max(rect.max().x),
                    y: acc.max().y.max(rect.max().y),
                },
            ),
        });
    }
    total
}

impl Query for Inside {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        let get_group = resolve_template(data, &self.get_group, "Inside.get_group")?;
        let set_group = resolve_template(data, &self.set_group, "Inside.set_group")?;
        let of_group = resolve_template(data, &self.of_group, "Inside.of_group")?;
        let of_index = self.of_index.resolve(data, "Inside.of_index")?;
        let tolerance = match &self.tolerance {
            Some(expression) => eval_number(data, expression, "Inside.tolerance")?,
            None => 0.0,
        };

        let (slots, container) = {
            let groups = data.groups.lock().unwrap();
            let Some(slots) = groups.get(&get_group) else {
                return Err(format!("Could not find '{}' in groups.", get_group));
            };
            let container = groups
                .get(&of_group)
                .and_then(|group| group.get(of_index))
                .cloned();
            (slots.clone(), container)
        };

        // A container that is not there yet is a question with no answer,
        // not a reason to lose the run: say so and write an empty group, so
        // the SetOps reading it downstream still find what they expect.
        let Some(container) = container else {
            eprintln!(
                "Inside: '{of_group}' has no slot {of_index} - '{set_group}' is empty"
            );
            data.groups.lock().unwrap().insert(set_group, Vec::new());
            return Ok(());
        };

        let new_group = {
            let shapes = data.shapes.lock().unwrap();
            let Some(frame) = slot_frame(&shapes, &container) else {
                eprintln!(
                    "Inside: the container in '{of_group}' has no extent - '{set_group}' is empty"
                );
                drop(shapes);
                data.groups.lock().unwrap().insert(set_group, Vec::new());
                return Ok(());
            };

            slots
                .iter()
                .filter(|slot| {
                    // The container is inside itself, and every program
                    // asking this question means "what else is in here" -
                    // the JavaScript this replaces spelled that `i !=
                    // face_i`. Compared by shape rather than by slot
                    // ordinal, which is the same thing whenever the group
                    // being searched is `main`, and right rather than
                    // accidental when it is not.
                    !slot.iter().any(|index| container.contains(index))
                })
                .filter(|slot| {
                    slot_frame(&shapes, slot).is_some_and(|s| {
                        s.min().x >= frame.min().x - tolerance
                            && s.max().x <= frame.max().x + tolerance
                            && s.min().y >= frame.min().y - tolerance
                            && s.max().y <= frame.max().y + tolerance
                    })
                })
                .cloned()
                .collect::<Vec<Vec<usize>>>()
        };

        data.groups.lock().unwrap().insert(set_group, new_group);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use geo::{LineString, Polygon};

    use crate::*;

    /// A square of `size`, with its bottom-left corner at (`x`, `y`).
    fn square(x: f64, y: f64, size: f64) -> Polygon {
        Polygon::new(
            LineString::from(vec![
                (x, y),
                (x + size, y),
                (x + size, y + size),
                (x, y + size),
            ]),
            vec![],
        )
    }

    /// Shapes with the indices they are written with, and `main` holding
    /// one slot each.
    ///
    /// Deliberately not the `From<Vec<Polygon>>` constructor: that orders
    /// shapes by the containment tree it builds at import, so a test whose
    /// whole point is one shape inside another gets its indices rearranged
    /// under it.
    fn data_with(shapes: Vec<Polygon>) -> Data {
        let len = shapes.len();
        let data = Data::default();
        *data.shapes.lock().unwrap() = shapes;
        *data.depths.lock().unwrap() = vec![0; len];
        data.groups
            .lock()
            .unwrap()
            .insert("main".into(), (0..len).map(|index| vec![index]).collect());
        data
    }

    fn run(data: &mut Data, tolerance: Option<&str>) -> Vec<Vec<usize>> {
        Inside {
            get_group: "main".into(),
            set_group: "in".into(),
            of_group: "face".into(),
            of_index: 0.into(),
            tolerance: tolerance.map(str::to_string),
        }
        .query(data)
        .expect("Inside should run");
        data.groups.lock().unwrap()["in"].clone()
    }

    #[test]
    fn keeps_what_is_inside_and_drops_what_is_not() {
        // 0: the face. 1: a part well inside it. 2: a shape beside it.
        let mut data = data_with(vec![
            square(0.0, 0.0, 10.0),
            square(1.0, 1.0, 2.0),
            square(100.0, 0.0, 1.0),
        ]);
        data.groups
            .lock()
            .unwrap()
            .insert("face".into(), vec![vec![0]]);

        assert_eq!(run(&mut data, None), vec![vec![1]]);
    }

    /// The container is inside its own box, and no program means to select
    /// it - `i != face_i` in the JavaScript this replaces.
    #[test]
    fn leaves_the_container_out() {
        let mut data = data_with(vec![square(0.0, 0.0, 10.0), square(1.0, 1.0, 2.0)]);
        data.groups
            .lock()
            .unwrap()
            .insert("face".into(), vec![vec![0]]);

        let kept = run(&mut data, None);
        assert!(!kept.contains(&vec![0]), "the face selected itself");
        assert_eq!(kept, vec![vec![1]]);
    }

    /// Artwork does not line up to the micron: a part drawn a hair proud of
    /// the face is still part of the face.
    #[test]
    fn tolerance_lets_a_shape_reach_slightly_past_the_edge() {
        let mut data = data_with(vec![square(0.0, 0.0, 10.0), square(0.0, 0.0, 10.005)]);
        data.groups
            .lock()
            .unwrap()
            .insert("face".into(), vec![vec![0]]);

        assert!(run(&mut data, None).is_empty(), "no tolerance, no match");
        assert_eq!(run(&mut data, Some("0.01")), vec![vec![1]]);
    }

    /// A slot is kept or dropped whole, on the box covering all of it -
    /// the same rule `frame(i)` follows for a multi-shape slot.
    #[test]
    fn a_slot_is_measured_as_one() {
        let mut data = data_with(vec![
            square(0.0, 0.0, 10.0),
            square(1.0, 1.0, 1.0),
            square(50.0, 0.0, 1.0),
        ]);
        {
            let mut groups = data.groups.lock().unwrap();
            groups.insert("face".into(), vec![vec![0]]);
            // One slot holding both the inside shape and the far one.
            groups.insert("main".into(), vec![vec![1, 2]]);
        }

        assert!(
            run(&mut data, None).is_empty(),
            "a slot reaching outside is dropped whole"
        );
    }

    /// A missing container writes an empty group and carries on, rather
    /// than ending the run - the SetOps downstream still find their group.
    #[test]
    fn a_missing_container_is_not_fatal() {
        let mut data = data_with(vec![square(0.0, 0.0, 10.0)]);
        assert_eq!(run(&mut data, None), Vec::<Vec<usize>>::new());
    }
}
