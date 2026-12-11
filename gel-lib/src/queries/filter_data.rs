use boa_engine::{js_string, property::Attribute, JsValue, Script, Source};
use serde::{Deserialize, Serialize};

use crate::*;

/// Drops the data keys a predicate rejects, leaving the geometry alone.
///
/// `SetData` can add keys and `replace` can wipe them, but neither can say
/// "keep these keys, whatever their values are" - replacing means knowing
/// every value in advance, which a program placing art does not.
///
/// The usual reason is an output that must not carry a key. CorelDRAW imports
/// a shape carrying an unknown `data-*` attribute as a **locked object**, so a
/// layout bound for Corel strips what Corel does not need first:
///
/// ```json
/// {"FilterData": {"get_group": "out", "code": "key == 'sign' || key == 'box'"}}
/// ```
///
/// A program that marks its own private keys with a prefix says so here,
/// rather than gel reserving a spelling: `"code": "key[0] != '_'"`.
///
/// This runs *before* `Emit`, so the keys are gone by the time shapes are
/// grouped into paths. Shapes that are left identical merge into one `<path>`,
/// which CorelDRAW opens as one object - so filter down to keys that still
/// differ per shape (`sign`, `box`) when one object each is wanted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterData {
    pub get_group: String,
    /// One slot, or every slot of the group when left out.
    #[serde(default)]
    pub get_index: Option<Index>,
    /// JavaScript run once per key, with `key` (the name) and `value` (the
    /// value) in scope. Return true to keep it. Anything that is not `true`
    /// drops the key, the same rule `Filter` uses for a slot.
    pub code: String,
}

impl Query for FilterData {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        let get_group = resolve_template(data, &self.get_group, "FilterData.get_group")?;

        let wanted = match &mut self.get_index {
            Some(index) => Some(index.resolve(data, "FilterData.get_index")?),
            None => None,
        };

        let indices: Vec<usize> = {
            let groups = data.groups.lock().unwrap();
            let Some(slots) = groups.get(&get_group) else {
                return Err(format!("Could not find '{get_group}' in groups."));
            };
            match wanted {
                Some(slot) => slots.get(slot).cloned().unwrap_or_default(),
                None => slots.iter().flatten().copied().collect(),
            }
        };

        // Parsed once for the whole instruction, not once per key - the same
        // reason `Filter` does it (issues.md #1: ~171 ms a call otherwise).
        let script = Script::parse(Source::from_bytes(&self.code), None, &mut data.context).ok();
        if script.is_none() {
            // Dropping every key because the predicate would not parse would
            // throw away the drawing's styling for a typo. Keep it all and say
            // so loudly instead.
            eprintln!(
                "FilterData: could not parse `{}` - no data was filtered on '{}'.",
                self.code, get_group
            );
            return Ok(());
        }
        let script = script.unwrap();

        let store = data.shape_data.clone();
        let mut store = store.lock().unwrap();

        for &shape in &indices {
            let Some(map) = store.get_mut(shape) else {
                continue;
            };
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                let value = map.get(&key).cloned().unwrap_or(serde_json::Value::Null);
                let as_js = JsValue::from_json(&value, &mut data.context)
                    .unwrap_or_else(|_| JsValue::undefined());
                let _ = data.context.register_global_property(
                    js_string!("key"),
                    js_string!(key.as_str()),
                    Attribute::all(),
                );
                let _ = data.context.register_global_property(
                    js_string!("value"),
                    as_js,
                    Attribute::all(),
                );
                let keep = matches!(
                    script.evaluate(&mut data.context),
                    Ok(JsValue::Boolean(true))
                );
                if !keep {
                    map.remove(&key);
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use serde_json::json;

    fn one_shape_with_data() -> Data {
        use geo::{LineString, Polygon};
        let square = Polygon::new(
            LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]),
            vec![],
        );
        let data = Data::from(vec![square]);
        data.sync_style_lengths();
        {
            let mut groups = data.groups.lock().unwrap();
            groups.insert("out".into(), vec![vec![0]]);
        }
        {
            let mut store = data.shape_data.lock().unwrap();
            store[0].insert("sign".into(), json!("ST 4A"));
            store[0].insert("box".into(), json!("3"));
            store[0].insert("_slot".into(), json!("7"));
            store[0].insert("glyph".into(), json!("A"));
        }
        data
    }

    fn run(code: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut data = one_shape_with_data();
        let mut q = FilterData {
            get_group: "out".into(),
            get_index: None,
            code: code.into(),
        };
        q.query(&mut data).unwrap();
        let store = data.shape_data.lock().unwrap();
        store[0].clone()
    }

    #[test]
    fn it_keeps_only_the_keys_the_predicate_accepts() {
        let left = run("key == 'sign' || key == 'box'");
        assert_eq!(left.get("sign"), Some(&json!("ST 4A")));
        assert_eq!(left.get("box"), Some(&json!("3")));
        assert_eq!(left.get("glyph"), None, "not asked for");
        assert_eq!(left.get("_slot"), None, "not asked for");
    }

    /// The reason this instruction exists: a program says which of its keys
    /// are private, instead of gel reserving a spelling in `save_svg`.
    #[test]
    fn a_program_can_hide_its_own_private_keys() {
        let left = run("key[0] != '_'");
        assert_eq!(left.get("_slot"), None, "private, dropped");
        assert_eq!(left.get("sign"), Some(&json!("ST 4A")));
        assert_eq!(left.get("glyph"), Some(&json!("A")));
    }

    /// The value is in scope too, not just the name.
    #[test]
    fn the_predicate_can_read_the_value() {
        let left = run("value == 'A'");
        assert_eq!(left.get("glyph"), Some(&json!("A")));
        assert_eq!(left.get("sign"), None);
    }

    /// A typo must not silently strip a drawing of its styling.
    #[test]
    fn a_predicate_that_will_not_parse_keeps_everything() {
        let left = run("key ==== ");
        assert_eq!(left.len(), 4, "nothing was dropped");
    }
}
