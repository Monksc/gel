use serde::{Deserialize, Serialize};

use crate::*;

/// Runs `instructions` once per subgroup of `get_group`, binding that subgroup
/// to `iterator_name` so the body can refer to "the sign being worked on".
///
/// Serde applies when `T` is itself serialisable (i.e. `LoopOver<Instruction>`);
/// the default `Box<dyn Query>` form stays usable in Rust but can't round-trip
/// through JSON, which is what a layout program needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopOver<T = Box<dyn Query>>
where
    T: Query,
{
    pub get_group: String,
    pub iterator_name: String,
    pub instructions: Vec<T>,
}

impl<T: Query> Query for LoopOver<T> {
    fn query(&mut self, data: &mut Data) -> Result<(), String> {
        let get_group = resolve_template(data, &self.get_group, "LoopOver.get_group")?;

        let groups = {
            let data_groups = data.groups.lock().unwrap();
            if let Some(group) = data_groups.get(&get_group) {
                group.clone()
            } else {
                return Err(format!("Could not find '{}' in groups.", get_group));
            }
        };

        let iterator_name = self.iterator_name.clone();

        let total = groups.len();
        let traced = crate::trace::enabled();
        let loop_started = std::time::Instant::now();

        for (index, group) in groups.clone().into_iter().enumerate() {
            let iter_started = std::time::Instant::now();
            let rss_before = if traced { crate::trace::rss_kb() } else { 0 };

            {
                let mut data_groups = data.groups.lock().unwrap();
                data_groups.insert(iterator_name.clone(), vec![group]);
            }

            for (step, instruction) in self.instructions.iter_mut().enumerate() {
                if crate::trace::level() >= 2 {
                    let step_started = std::time::Instant::now();
                    let step_rss = crate::trace::rss_kb();
                    instruction.query(data)?;
                    eprintln!(
                        "TRACE   loop={} iter={}/{} step={} ms={} rss_mb={}->{}",
                        get_group,
                        index + 1,
                        total,
                        step,
                        step_started.elapsed().as_millis(),
                        step_rss / 1024,
                        crate::trace::rss_kb() / 1024,
                    );
                } else {
                    instruction.query(data)?;
                }
            }

            if traced {
                let (shapes, names, entries) = crate::trace::store(data);
                eprintln!(
                    "TRACE loop={} iter={}/{} ms={} elapsed_s={:.1} rss_mb={}->{} \
shapes={} groups={} idx={}",
                    get_group,
                    index + 1,
                    total,
                    iter_started.elapsed().as_millis(),
                    loop_started.elapsed().as_secs_f64(),
                    rss_before / 1024,
                    crate::trace::rss_kb() / 1024,
                    shapes,
                    names,
                    entries,
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use geo::polygon;

    use crate::*;

    #[test]
    fn it_works() {
        let mut data = Data::from(vec![polygon! {(0.0, 0.0).into()}]);

        let instructions: Vec<Box<dyn Query>> = vec![
            Box::from(GroupBy {
                set_group: "output".into(),
                get_group: "main".into(),
                code: "true".into(),
            }),
            Box::from(Filter {
                set_group: "output".into(),
                get_group: "main".into(),
                code: "true".into(),
            }),
        ];
        let mut loopover = LoopOver {
            get_group: "main".into(),
            iterator_name: "iter".into(),
            instructions,
        };

        if let Err(err) = loopover.query(&mut data) {
            eprintln!("Error: {}", err);
            assert!(false);
        }

        let groups = data.groups.lock().unwrap();

        let main = groups.get("main");
        assert!(main.is_some());
        let main = main.unwrap();
        assert_eq!(main, &vec![vec![0]]);

        let output = groups.get("output");
        assert!(output.is_some());
        let output = output.unwrap();
        assert_eq!(output, &vec![vec![0]]);
    }
}
