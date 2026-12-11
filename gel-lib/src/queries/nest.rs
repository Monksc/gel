//! The `Nest` instruction: irregular-polygon bin packing via `jagua-rs` +
//! its `lbf` reference optimizer.
//!
//! Behind the `nest` feature, because those are git dependencies (`lbf` is
//! not published) and consumers that only run queries should not build a
//! packing engine they never call. A program containing `Nest` fails to
//! parse without the feature - `unknown variant 'Nest'` - which is the
//! failure we want: refuse the program rather than quietly produce a layout
//! with nothing nested.
//!
//! Unlike `gel-mcp`'s `nest` tool, which hands placement data back to a
//! caller to apply, this applies the placements itself and writes the placed
//! geometry into groups - one slot per sheet - so the rest of a program can
//! measure and emit sheets with the ordinary group accessors.

use geo::{Centroid, Rotate, Translate};
use jagua_rs::collision_detection::CDEConfig;
use jagua_rs::geometry::fail_fast::SPSurrogateConfig;
use jagua_rs::io::ext_repr::{ExtContainer, ExtItem, ExtShape, ExtSPolygon};
use jagua_rs::io::import::Importer;
use jagua_rs::probs::bpp::io::ext_repr::{ExtBPInstance, ExtBin, ExtItem as ExtBPItem};
use jagua_rs::probs::bpp::io::import_instance;
use lbf::config::LBFConfig;
use lbf::opt::lbf_bpp::LBFOptimizerBP;
use rand::SeedableRng;
use rand::rngs::SmallRng;
use serde::{Deserialize, Serialize};

use crate::*;

/// Packs a group's shapes onto sheets.
///
/// `set_group` receives the placed geometry, one slot per sheet, so
/// `len(set_group)` is the sheet count and `frame(set_group, n)` is what
/// landed on sheet n. `set_sheets_group`, when given, receives one rectangle
/// per sheet - the stock outline - which is what a header should anchor to,
/// since the parts alone do not reach the sheet's edges.
///
/// Note on what is deliberately absent: there is no `origin` (laser packs
/// top-left, milling bottom-left per asgdraw.txt) and no `allow_mirror`.
/// `lbf` packs from its own origin and `jagua-rs`'s item API exposes only
/// `allowed_orientations`, with no mirroring - so both would be
/// accept-and-ignore, which is worse than not offering them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Nest {
    pub get_group: String,
    pub set_group: String,
    /// Optional: one rectangle per sheet, for anchoring and plate borders.
    #[serde(default)]
    pub set_sheets_group: Option<String>,
    /// Expression, in drawing units.
    pub sheet_width: String,
    /// Expression, in drawing units.
    pub sheet_height: String,
    /// Expression. Gap held between parts - kerf plus handling clearance.
    /// This is the gap between one part and the next, and nothing else:
    /// what is kept clear at the stock edge is `padding`.
    #[serde(default)]
    pub spacing: Option<String>,
    /// Expression. Stock kept clear inside every sheet edge - clamp room,
    /// a plate border, the bit of a sheet the machine cannot reach.
    /// Defaults to 0, which lets a part run out to the edge.
    #[serde(default)]
    pub padding: Option<String>,
    /// Expressions. One edge's padding, where it differs from the rest.
    /// Each falls back to `padding`, and `padding` to 0.
    #[serde(default)]
    pub padding_left: Option<String>,
    #[serde(default)]
    pub padding_right: Option<String>,
    #[serde(default)]
    pub padding_top: Option<String>,
    #[serde(default)]
    pub padding_bottom: Option<String>,
    /// Orientations a part may be placed at, in degrees. Defaults to `[0]`
    /// (no rotation), matching how these sheets are cut today.
    #[serde(default)]
    pub rotations: Option<Vec<f64>>,
}

fn eval_number(data: &mut Data, expression: &str, field: &str) -> Result<f64, String> {
    use boa_engine::{JsValue, Source};
    let value = data
        .context
        .eval(Source::from_bytes(expression))
        .map_err(|err| format!("could not evaluate {field} ({expression:?}): {err}"))?;
    match value {
        JsValue::Integer(n) => Ok(n as f64),
        JsValue::Rational(n) => Ok(n),
        other => Err(format!(
            "{field} ({expression:?}) evaluated to {other:?}, which is not a number"
        )),
    }
}

impl Query for Nest {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        let get_group = resolve_template(data, &self.get_group, "Nest.get_group")?;
        let set_group = resolve_template(data, &self.set_group, "Nest.set_group")?;
        let set_sheets_group = match &self.set_sheets_group {
            Some(name) => Some(resolve_template(data, name, "Nest.set_sheets_group")?),
            None => None,
        };
        let sheet_width = eval_number(data, &self.sheet_width, "Nest.sheet_width")? as f32;
        let sheet_height = eval_number(data, &self.sheet_height, "Nest.sheet_height")? as f32;
        let spacing = match &self.spacing {
            Some(expression) => Some(eval_number(data, expression, "Nest.spacing")? as f32),
            None => None,
        };
        let padding = match &self.padding {
            Some(expression) => Some(eval_number(data, expression, "Nest.padding")? as f32),
            None => None,
        };
        let padding_left = match &self.padding_left {
            Some(expression) => eval_number(data, expression, "Nest.padding_left")? as f32,
            None => padding.unwrap_or(0.0),
        };
        let padding_right = match &self.padding_right {
            Some(expression) => eval_number(data, expression, "Nest.padding_right")? as f32,
            None => padding.unwrap_or(0.0),
        };
        let padding_top = match &self.padding_top {
            Some(expression) => eval_number(data, expression, "Nest.padding_top")? as f32,
            None => padding.unwrap_or(0.0),
        };
        let padding_bottom = match &self.padding_bottom {
            Some(expression) => eval_number(data, expression, "Nest.padding_bottom")? as f32,
            None => padding.unwrap_or(0.0),
        };
        // Handed over in degrees, which is what jagua-rs's `import_item`
        // expects - it calls `to_radians` on them itself. Converting here as
        // well meant 90 arrived as 1.57 degrees, so a part that only fits
        // turned on its side was never turned and spilled onto a sheet of
        // its own. `[0]` hid it: zero radians is zero degrees, and that is
        // the only rotation the layout programs use today.
        let rotations: Vec<f32> = self
            .rotations
            .clone()
            .unwrap_or_else(|| vec![0.0])
            .into_iter()
            .map(|degrees| degrees as f32)
            .collect();

        // One nest item per shape index; group entries are flattened, so
        // narrowing to just the outer profiles is the program's job.
        let gel_indexes: Vec<usize> = {
            let groups = data.groups.lock().unwrap();
            let entries = groups
                .get(&get_group)
                .ok_or_else(|| format!("Nest: unknown group '{get_group}'"))?;
            entries.iter().flatten().copied().collect()
        };
        if gel_indexes.is_empty() {
            return Err(format!("Nest: group '{get_group}' has no shapes"));
        }

        let items: Vec<ExtBPItem> = {
            let shapes = data.shapes.lock().unwrap();
            let mut items = Vec::with_capacity(gel_indexes.len());
            for (jagua_id, &gel_idx) in gel_indexes.iter().enumerate() {
                let polygon = shapes
                    .get(gel_idx)
                    .ok_or_else(|| format!("Nest: shape index {gel_idx} out of range"))?;
                let points: Vec<(f32, f32)> = polygon
                    .exterior()
                    .points()
                    .map(|p| (p.x() as f32, p.y() as f32))
                    .collect();
                if points.len() < 3 {
                    return Err(format!(
                        "Nest: shape {gel_idx} has fewer than 3 exterior points"
                    ));
                }
                items.push(ExtBPItem {
                    base: ExtItem {
                        id: jagua_id as u64,
                        allowed_orientations: Some(rotations.clone()),
                        shape: ExtShape::SimplePolygon(ExtSPolygon(points)),
                        min_quality: None,
                    },
                    demand: 1,
                });
            }
            items
        };

        // The gap between parts and the margin at the stock edge are two
        // different things, and jagua-rs only takes one number. It enforces
        // `spacing` by inflating every item by half of it and deflating the
        // container by the same, so a real part edge always comes to rest a
        // whole `spacing` inside whatever rectangle it is handed - edge
        // margin it was never asked for, pinned to the part-to-part gap.
        //
        // So the rectangle is the sheet inset by `padding` and let back out
        // by `spacing`: the deflation then lands exactly `padding` inside
        // the real stock, which is the margin that was asked for. With no
        // spacing it is simply the sheet inset by the padding, and with no
        // padding - the default - a part may run out to the sheet edge,
        // which is what the stock allows.
        //
        // Pinning the two together is not free. A 5.875" sign fits twice
        // into a 12" sheet with 0.125" between them (11.875"); charge that
        // 0.125" at each edge as well and it needs 12.125", so a job nests
        // one row deep and takes seven sheets where four would hold it.
        //
        // Negative is fine and meant: padding wider than the spacing shrinks
        // the rectangle instead of growing it.
        let spacing_at_edge = spacing.unwrap_or(0.0);
        let grow_left = spacing_at_edge - padding_left;
        let grow_right = spacing_at_edge - padding_right;
        let grow_top = spacing_at_edge - padding_top;
        let grow_bottom = spacing_at_edge - padding_bottom;

        let ext_instance = ExtBPInstance {
            name: format!("{get_group}->{set_group}"),
            items,
            bins: vec![ExtBin {
                base: ExtContainer {
                    id: 0,
                    shape: ExtShape::Rectangle {
                        x_min: -grow_left,
                        y_min: -grow_bottom,
                        width: sheet_width + grow_left + grow_right,
                        height: sheet_height + grow_bottom + grow_top,
                    },
                    zones: vec![],
                },
                stock: usize::MAX,
                cost: 1,
            }],
        };

        let importer = Importer::new(
            CDEConfig {
                quadtree_depth: 5,
                cd_threshold: 16,
                item_surrogate_config: SPSurrogateConfig::none(),
            },
            None,
            spacing,
            None,
        );
        let instance = import_instance(&importer, &ext_instance).map_err(|e| e.to_string())?;

        let mut config = LBFConfig::default();
        config.min_item_separation = spacing;

        // Fixed seed: the same program over the same artwork must produce the
        // same layout, or a re-run silently renests a job already on the floor.
        let rng = SmallRng::seed_from_u64(42);
        let mut optimizer = LBFOptimizerBP::new(instance.clone(), config, rng);
        let solution = optimizer.solve();

        // Apply each placement to the real geometry. Same composition
        // `gel-mcp`'s place_groups_and_render uses: rotate about the shape's
        // own centroid, then translate so that centroid lands where the
        // packer put it.
        // Each placed shape is the *same* shape moved onto a sheet, so its
        // source index travels with it and its data comes along.
        let mut per_sheet: Vec<(Vec<geo::Polygon>, Vec<usize>)> = Vec::new();
        {
            let shapes = data.shapes.lock().unwrap();
            for snapshot in solution.layout_snapshots.values() {
                let mut placed_polygons = Vec::new();
                let mut placed_sources = Vec::new();
                for placed in snapshot.placed_items.values() {
                    let gel_idx = gel_indexes[placed.item_id as usize];
                    let original = &shapes[gel_idx];
                    let pivot = original
                        .centroid()
                        .ok_or_else(|| format!("Nest: shape {gel_idx} has no centroid"))?;
                    let degrees = placed.d_transf.rotation.to_degrees() as f64;
                    let tx = placed.d_transf.translation.0.into_inner() as f64;
                    let ty = placed.d_transf.translation.1.into_inner() as f64;
                    let rotated = original.rotate_around_point(degrees, pivot);
                    placed_polygons.push(rotated.translate(tx - pivot.x(), ty - pivot.y()));
                    placed_sources.push(gel_idx);
                }
                per_sheet.push((placed_polygons, placed_sources));
            }
        }

        // One slot per sheet, so `len(group)` is the sheet count and
        // `LoopOver` walks sheets.
        {
            let mut shapes = data.shapes.lock().unwrap();
            let mut depths = data.depths.lock().unwrap();
            let mut store = data.shape_data.lock().unwrap();
            let mut groups = data.groups.lock().unwrap();

            groups.insert(set_group.clone(), Vec::new());
            for (sheet_index, (polygons, sources)) in per_sheet.iter().enumerate() {
                write_result_slot(
                    &mut shapes,
                    &mut depths,
                    &mut store,
                    &mut groups,
                    &set_group,
                    sheet_index,
                    polygons.clone(),
                    SourceData::PerShape(sources),
                );
            }

            if let Some(sheets_group) = &set_sheets_group {
                groups.insert(sheets_group.clone(), Vec::new());
                for sheet_index in 0..per_sheet.len() {
                    let rect = geo::Polygon::new(
                        geo::LineString::from(vec![
                            (0.0, 0.0),
                            (sheet_width as f64, 0.0),
                            (sheet_width as f64, sheet_height as f64),
                            (0.0, sheet_height as f64),
                            (0.0, 0.0),
                        ]),
                        vec![],
                    );
                    // The sheet outline is drawn here, not derived from any
                    // shape on it, so it starts with no data of its own.
                    write_result_slot(
                        &mut shapes,
                        &mut depths,
                        &mut store,
                        &mut groups,
                        sheets_group,
                        sheet_index,
                        vec![rect],
                        SourceData::None,
                    );
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use geo::polygon;

    use crate::*;

    fn unit_square_at(x: f64, y: f64) -> geo::Polygon {
        polygon![
            (x: x, y: y), (x: x + 1.0, y: y),
            (x: x + 1.0, y: y + 1.0), (x: x, y: y + 1.0)
        ]
    }

    #[test]
    fn packs_everything_onto_one_sheet_when_it_fits() {
        // Four 1x1 squares, scattered, onto a 10x10 sheet.
        let mut data = Data::from(vec![
            unit_square_at(0.0, 0.0),
            unit_square_at(20.0, 0.0),
            unit_square_at(0.0, 20.0),
            unit_square_at(20.0, 20.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: Some("plates".into()),
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: Some("0.125".into()),
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        let groups = data.groups.lock().unwrap();
        let sheets = &groups["sheets"];
        assert_eq!(sheets.len(), 1, "four 1x1 parts fit on one 10x10 sheet");
        assert_eq!(sheets[0].len(), 4, "every part should be placed");
        assert_eq!(groups["plates"].len(), 1, "one plate outline per sheet");
    }

    #[test]
    fn spills_onto_more_sheets_when_it_does_not_fit() {
        // Four 1x1 squares onto a 1.2x1.2 sheet: only one fits per sheet.
        let mut data = Data::from(vec![
            unit_square_at(0.0, 0.0),
            unit_square_at(20.0, 0.0),
            unit_square_at(0.0, 20.0),
            unit_square_at(20.0, 20.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "1.2".into(),
            sheet_height: "1.2".into(),
            spacing: None,
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        let groups = data.groups.lock().unwrap();
        assert_eq!(groups["sheets"].len(), 4, "one part per sheet");
    }

    #[test]
    fn placed_geometry_lands_inside_the_sheet() {
        // The point of applying placements rather than returning them: the
        // shapes in the result must actually sit on the stock.
        let mut data = Data::from(vec![
            unit_square_at(0.0, 0.0),
            unit_square_at(50.0, 50.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: None,
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        for slot in &groups["sheets"] {
            for &i in slot {
                let frame = shapes[i].bounding_rect().unwrap();
                assert!(
                    frame.min().x >= -1e-6 && frame.min().y >= -1e-6,
                    "part starts off the sheet at {:?}", frame.min());
                assert!(
                    frame.max().x <= 10.0 + 1e-6 && frame.max().y <= 10.0 + 1e-6,
                    "part runs past the sheet at {:?}", frame.max());
            }
        }
    }

    /// The regression: `spacing` is the gap between parts, not a margin
    /// around the stock. Two rows of 5.875" with 0.125" between them is
    /// 11.875", which fits a 12" sheet; charge that 0.125" at each edge as
    /// well and it needs 12.125" and costs a second sheet.
    ///
    /// Four parts, not two: two sit side by side in one row either way
    /// (15.865" across a 19" sheet), so a two-part case passes whatever the
    /// edge does and proves nothing. Four is the smallest number that
    /// forces a second row and so can tell the two behaviours apart.
    #[test]
    fn spacing_is_not_charged_against_the_sheet_edge() {
        fn part_at(y: f64) -> geo::Polygon {
            polygon![
                (x: 0.0, y: y), (x: 7.87, y: y),
                (x: 7.87, y: y + 5.875), (x: 0.0, y: y + 5.875)
            ]
        }

        let mut data = Data::from(vec![
            part_at(0.0),
            part_at(50.0),
            part_at(100.0),
            part_at(150.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "19".into(),
            sheet_height: "12".into(),
            spacing: Some("0.125".into()),
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: Some(vec![0.0]),
        })])
        .expect("nest should succeed");

        let groups = data.groups.lock().unwrap();
        assert_eq!(
            groups["sheets"].len(),
            1,
            "two rows of two fit one 12\" sheet with 0.125\" between them",
        );
    }

    /// Padding is the margin at the stock edge, and it is its own number:
    /// clamp room, a plate border, the strip the machine cannot reach.
    #[test]
    fn padding_keeps_parts_off_every_sheet_edge() {
        let mut data = Data::from(vec![
            unit_square_at(0.0, 0.0),
            unit_square_at(50.0, 50.0),
            unit_square_at(100.0, 100.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: None,
            padding: Some("1".into()),
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        for slot in &groups["sheets"] {
            for &i in slot {
                let frame = shapes[i].bounding_rect().unwrap();
                assert!(
                    frame.min().x >= 1.0 - 1e-6 && frame.min().y >= 1.0 - 1e-6,
                    "part is inside the padding at {:?}", frame.min());
                assert!(
                    frame.max().x <= 9.0 + 1e-6 && frame.max().y <= 9.0 + 1e-6,
                    "part is inside the padding at {:?}", frame.max());
            }
        }
    }

    /// One edge may differ from the rest - a sheet clamped down one side
    /// only. `lbf` packs from the bottom-left, so the first part lands on
    /// the left padding with nothing under it.
    #[test]
    fn padding_can_differ_per_edge() {
        let mut data = Data::from(vec![unit_square_at(0.0, 0.0)]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: None,
            padding: None,
            padding_left: Some("2".into()),
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        let frame = shapes[groups["sheets"][0][0]].bounding_rect().unwrap();
        // 0.01" either way: `lbf` packs to its own granularity and lands a
        // thousandth or two off flush, which is nothing against the 2" this
        // is telling apart.
        assert!(
            (frame.min().x - 2.0).abs() < 0.01,
            "left padding not held: x starts at {}", frame.min().x);
        assert!(
            frame.min().y.abs() < 0.01,
            "bottom padding was applied and should not be: y starts at {}",
            frame.min().y);
    }

    /// Padding defaults to nothing, so a part may run out to the stock
    /// edge - which is what the sheet allows, and what the laser expects.
    #[test]
    fn without_padding_a_part_may_sit_flush_to_the_edge() {
        let mut data = Data::from(vec![unit_square_at(0.0, 0.0)]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: Some("0.5".into()),
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        let frame = shapes[groups["sheets"][0][0]].bounding_rect().unwrap();
        assert!(
            frame.min().x.abs() < 0.01 && frame.min().y.abs() < 0.01,
            "spacing was charged at the edge: part starts at {:?}",
            frame.min());
    }

    /// Edge-flush is allowed, but nothing may run off the stock.
    #[test]
    fn parts_still_stay_on_the_sheet_when_spacing_is_given() {
        let mut data = Data::from(vec![
            unit_square_at(0.0, 0.0),
            unit_square_at(50.0, 50.0),
        ]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: Some("0.5".into()),
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        for slot in &groups["sheets"] {
            for &i in slot {
                let frame = shapes[i].bounding_rect().unwrap();
                assert!(
                    frame.min().x >= -1e-6 && frame.min().y >= -1e-6,
                    "part starts off the sheet at {:?}", frame.min());
                assert!(
                    frame.max().x <= 10.0 + 1e-6 && frame.max().y <= 10.0 + 1e-6,
                    "part runs past the sheet at {:?}", frame.max());
            }
        }
    }

    /// The regression: a rotation given in degrees must be applied as that
    /// many degrees. A 2x1 part does not fit a 1.5" wide sheet lying down,
    /// and does fit standing up - so if the 90 is honoured there is one
    /// sheet, and if it is quietly scaled down to 1.57 degrees there are two.
    #[test]
    fn a_rotation_is_in_degrees() {
        fn wide_part_at(y: f64) -> geo::Polygon {
            polygon![
                (x: 0.0, y: y), (x: 2.0, y: y),
                (x: 2.0, y: y + 1.0), (x: 0.0, y: y + 1.0)
            ]
        }

        let mut data = Data::from(vec![wide_part_at(0.0), wide_part_at(50.0)]);

        data.query(vec![Instruction::Nest(Nest {
            get_group: "main".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "1.5".into(),
            sheet_height: "5".into(),
            spacing: None,
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: Some(vec![90.0]),
        })])
        .expect("nest should succeed");

        use geo::BoundingRect;
        let groups = data.groups.lock().unwrap();
        let shapes = data.shapes.lock().unwrap();
        assert_eq!(
            groups["sheets"].len(),
            1,
            "both parts fit one sheet once they are stood on end",
        );
        for &i in groups["sheets"][0].iter() {
            let frame = shapes[i].bounding_rect().unwrap();
            assert!(
                (frame.width() - 1.0).abs() < 1e-3
                    && (frame.height() - 2.0).abs() < 1e-3,
                "part was not turned: {} x {}", frame.width(), frame.height());
        }
    }

    #[test]
    fn an_empty_group_is_an_error() {
        let mut data = Data::from(vec![unit_square_at(0.0, 0.0)]);
        let result = data.query(vec![Instruction::Nest(Nest {
            get_group: "nothing_here".into(),
            set_group: "sheets".into(),
            set_sheets_group: None,
            sheet_width: "10".into(),
            sheet_height: "10".into(),
            spacing: None,
            padding: None,
            padding_left: None,
            padding_right: None,
            padding_top: None,
            padding_bottom: None,
            rotations: None,
        })]);
        assert!(result.is_err(), "nesting an unknown group should fail loudly");
    }
}
