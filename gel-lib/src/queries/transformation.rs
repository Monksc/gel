use boa_engine::Source;
use geo::{AffineOps, AffineTransform};
use serde::{Deserialize, Serialize};

use crate::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transformation {
    pub set_group: String,
    pub get_group: String,
    pub transformation: [String; 6],
}

impl Query for Transformation {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        let get_group = resolve_template(data, &self.get_group, "Transformation.get_group")?;
        let set_group = resolve_template(data, &self.set_group, "Transformation.set_group")?;

        let shapes_indexes = {
            let groups = data.groups.lock().unwrap();
            let Some(shapes_indexes) = groups.get(&get_group) else {
                return Err(format!("Could not find '{}' in groups.", get_group));
            };
            shapes_indexes.clone()
        };

        let mut t_matrix = [0.; 6];
        for i in 0..6 {
            if let Ok(value) = data
                .context
                .eval(Source::from_bytes(&self.transformation[i]))
            {
                if let Ok(value) = value.to_f32(&mut data.context) {
                    t_matrix[i] = value as f64;
                }
            }
        }

        let transformation = AffineTransform::new(
            t_matrix[0],
            t_matrix[1],
            t_matrix[2],
            t_matrix[3],
            t_matrix[4],
            t_matrix[5],
        );

        let mut new_group = Vec::new();

        let mut shapes = data.shapes.lock().unwrap();

        let mut new_shapes = Vec::new();
        let mut sources = Vec::new();

        for shapes_index in shapes_indexes {
            let mut ng = Vec::new();
            for index in shapes_index {
                ng.push(new_shapes.len() + shapes.len());
                new_shapes.push(shapes[index].affine_transform(&transformation));
                sources.push(index);
            }
            new_group.push(ng);
        }

        let mut groups = data.groups.lock().unwrap();
        groups.insert(set_group.clone(), new_group);

        let base = shapes.len();
        shapes.append(&mut new_shapes);
        drop(shapes);
        drop(groups);

        // A transformation is a copy, so each new shape carries its source's
        // data (fill, stroke, ...). Computed geometry - an offset, a boolean -
        // has no source shape and correctly starts empty, which is what
        // `Data::sync_style_lengths` backfills. A moved copy has exactly one
        // source, and carrying its data is what makes it a copy of the art
        // rather than a blank outline of it.
        let mut store = data.shape_data.lock().unwrap();
        let total = base + sources.len();
        if store.len() < total {
            store.resize(total, serde_json::Map::new());
        }
        for (j, &src) in sources.iter().enumerate() {
            let copy = store.get(src).cloned().unwrap_or_default();
            store[base + j] = copy;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use serde_json::json;

    /// Two squares, each with its own colour - the shape of flat-print art.
    fn two_coloured_shapes() -> Data {
        use geo::{LineString, Polygon};
        let square = |x: f64| {
            Polygon::new(
                LineString::from(vec![(x, 0.0), (x + 1.0, 0.0), (x + 1.0, 1.0), (x, 1.0)]),
                vec![],
            )
        };
        let data = Data::from(vec![square(0.0), square(10.0)]);
        data.sync_style_lengths();
        {
            let mut groups = data.groups.lock().unwrap();
            groups.insert("art".into(), vec![vec![0, 1]]);
        }
        {
            let mut store = data.shape_data.lock().unwrap();
            store[0].insert("fill".into(), json!("red"));
            store[1].insert("fill".into(), json!("blue"));
        }
        data
    }

    /// Each copy keeps ITS OWN source's colour. `SetData` cannot express this -
    /// it sets one value across a group - which is why placing flat-print art
    /// came out colourless before.
    #[test]
    fn a_moved_copy_keeps_each_shapes_own_data() {
        let mut data = two_coloured_shapes();
        let mut t = Transformation {
            set_group: "moved".into(),
            get_group: "art".into(),
            transformation: ["1", "0", "0", "1", "5", "0"].map(String::from),
        };
        t.query(&mut data).unwrap();

        let store = data.shape_data.lock().unwrap();
        assert_eq!(store.len(), 4, "two copies should have data of their own");
        assert_eq!(store[0].get("fill"), Some(&json!("red")), "source untouched");
        assert_eq!(store[1].get("fill"), Some(&json!("blue")), "source untouched");
        assert_eq!(store[2].get("fill"), Some(&json!("red")), "copy of the red one");
        assert_eq!(store[3].get("fill"), Some(&json!("blue")), "copy of the blue one");
    }
}
