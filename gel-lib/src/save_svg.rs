use geo::{BoundingRect, Coord, MultiPolygon, Polygon, Scale, Translate};

use crate::curve_fit::{self, Options, Segment};

/// What `Emit` asks of the writer. Both fields off is exactly the output
/// gel has always produced.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SvgOptions {
    /// Round every coordinate to this many decimal places. See
    /// [`coordinate`].
    pub decimals: Option<u32>,
    /// Replace runs of tessellated points with cubic curves, accurate to
    /// within this many inches. Left out, nothing changes and every segment
    /// is written as `L`. See [`crate::curve_fit`].
    pub curves: Option<f64>,
}

/// One coordinate, as it goes into a path.
///
/// `decimals` is what makes an emitted layout a reasonable size. The
/// geometry Clipper hands back is already on the `CLIPPER_FACTOR` grid -
/// exact multiples of 0.0001in - but `polygons_to_svg_styled` then
/// translates it so the layout's minimum sits at the origin, and that
/// translation is ordinary f64 arithmetic. A sheet placed at an
/// accumulated offset comes back as `8.56310012664795`: the `8.5631` is
/// the real coordinate and the `0.000000126647949` is the translation's
/// rounding error. Rust prints the shortest string that round-trips, and
/// for a value that close to a grid multiple that is the whole 17-digit
/// expansion.
///
/// So rounding here does not throw geometry away - at four decimals it
/// throws the translation error away and writes the coordinate the
/// geometry already had. Measured on a 55-sign layout: 61.6MB to 28.3MB.
///
/// `None` keeps the old behaviour (full `Display`), because a program that
/// has not asked for a precision should not silently get one.
fn coordinate(value: f64, decimals: Option<u32>) -> String {
    match decimals {
        // Round, then let `Display` pick the shortest form, rather than
        // `{:.4}` - which would pad `0.5` out to `0.5000` and give back a
        // good part of what the rounding just saved.
        Some(places) => {
            let scale = 10f64.powi(places as i32);
            let rounded = (value * scale).round() / scale;
            // `-0` is a real f64 and prints with the sign. It is the same
            // point as `0`, and a layout translated to the origin produces
            // a lot of them.
            if rounded == 0.0 {
                "0".to_string()
            } else {
                format!("{rounded}")
            }
        }
        None => format!("{value}"),
    }
}

/// One closed ring as path data, starting with `M` and ending with `Z`.
///
/// With `curves` set, the ring is refitted with cubics to within that many
/// inches (see [`crate::curve_fit`]). Without it, every segment is written
/// as `L`, exactly as gel has always written them.
fn ring_to_svg_path(points: &[Coord<f64>], options: SvgOptions) -> String {
    let Some(first) = points.first() else {
        return String::new();
    };
    let c = |v: f64| coordinate(v, options.decimals);

    if let Some(tolerance) = options.curves {
        if let Some((start, segments)) =
            curve_fit::fit_ring(points, &Options::new(tolerance))
        {
            let mut d = format!("M {} {}", c(start.x), c(start.y));
            for segment in segments {
                match segment {
                    Segment::Line(p) => d += &format!(" L {} {}", c(p.x), c(p.y)),
                    Segment::Cubic(a, b, p) => {
                        d += &format!(
                            " C {} {} {} {} {} {}",
                            c(a.x),
                            c(a.y),
                            c(b.x),
                            c(b.y),
                            c(p.x),
                            c(p.y)
                        )
                    }
                }
            }
            d += " Z";
            return d;
        }
        // Too short to be worth fitting, or nothing came back. Lines, as
        // before - never an error, never a dropped ring.
    }

    let mut d = format!("M {} {}", c(first.x), c(first.y));
    for p in &points[1..] {
        d += &format!(" L {} {}", c(p.x), c(p.y));
    }
    d += " Z";
    d
}

/// Convert a geo::Polygon<f64> into an SVG path string
fn polygon_to_svg_path(polygon: &Polygon<f64>, options: SvgOptions) -> String {
    let mut d = ring_to_svg_path(&polygon.exterior().0, options);

    // Interior rings (holes)
    for interior in polygon.interiors() {
        let ring = ring_to_svg_path(&interior.0, options);
        if !ring.is_empty() {
            if !d.is_empty() {
                d.push(' ');
            }
            d += &ring;
        }
    }

    d
}

/// Convert multiple polygons into a full SVG document
pub fn polygons_to_svg(polygons: &[Polygon<f64>]) -> String {
    let mut polygons = MultiPolygon::new(polygons.iter().map(|polygon| polygon.clone()).collect());

    polygons.scale_xy_mut(1.0, -1.0);
    let frame = polygons.bounding_rect().unwrap();
    polygons.translate_mut(-frame.min().x, -frame.min().y);

    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}in" height="{}in" viewBox="0 0 {} {}">"#,
        frame.width(),
        frame.height(),
        frame.width(),
        frame.height(),
    );

    for poly in polygons.0 {
        let path_data = polygon_to_svg_path(&poly, SvgOptions::default());
        svg += &format!(
            r#"<path d="{}" fill="none" stroke="black" stroke-width="0.0005in"/>"#,
            path_data
        );
    }

    svg += "</svg>";
    svg
}

/// Same viewBox/transform handling as `polygons_to_svg`, but each polygon
/// keeps its own fill/stroke instead of the forced `fill=none stroke=black`
/// outline look - for a "what does the finished sign actually look like"
/// render rather than a toolpath/outline one. `styles[i]` is
/// `(fill, stroke)`, each either a `"rgba(r,g,b,a)"` string (as produced by
/// gel's `fill_color`/`stroke_color`) or `None` for `"none"`.
/// How one shape should be painted, plus whatever else its data map carried.
///
/// `extra` becomes `data-*` attributes. That is what makes the open shape
/// store useful beyond paint: a milling tool number or a 3-D print
/// orientation survives into the emitted file for a downstream step to read,
/// without `Emit` needing to know what it means.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PathStyle {
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub stroke_width: Option<String>,
    /// Sorted, so two shapes with the same data group together.
    pub extra: Vec<(String, String)>,
}

pub fn polygons_to_svg_styled(polygons: &[Polygon<f64>], styles: &[PathStyle]) -> String {
    polygons_to_svg_styled_with(polygons, styles, SvgOptions::default())
}

/// As `polygons_to_svg_styled`, with coordinate rounding and arc fitting as
/// `options` asks. See [`coordinate`] and [`crate::arc_fit`].
pub fn polygons_to_svg_styled_with(
    polygons: &[Polygon<f64>],
    styles: &[PathStyle],
    options: SvgOptions,
) -> String {
    assert_eq!(
        polygons.len(),
        styles.len(),
        "polygons_to_svg_styled: styles must be 1:1 with polygons"
    );

    let mut polygons = MultiPolygon::new(polygons.iter().map(|polygon| polygon.clone()).collect());

    polygons.scale_xy_mut(1.0, -1.0);
    let frame = polygons.bounding_rect().unwrap();
    polygons.translate_mut(-frame.min().x, -frame.min().y);

    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}in" height="{}in" viewBox="0 0 {} {}">"#,
        frame.width(),
        frame.height(),
        frame.width(),
        frame.height(),
    );

    // Group shapes by (fill, stroke) and emit ONE <path> per group with
    // fill-rule="evenodd", instead of one <path> per shape. A glyph's outer
    // contour and its inner counter are separate shapes here (gel doesn't
    // store nested holes as one Polygon's interior rings - depth_tree
    // tracks nesting separately), but they typically share the same fill.
    // Drawing them as independent opaque paths paints the counter solid
    // instead of punching a hole through the contour; combining same-style
    // shapes into one evenodd path makes nested same-color regions
    // alternate fill/hole correctly - the standard way to render vector
    // art with holes, not a hack specific to text.
    let mut order: Vec<PathStyle> = Vec::new();
    let mut path_data_by_style: std::collections::HashMap<PathStyle, String> =
        std::collections::HashMap::new();
    for (poly, style) in polygons.0.iter().zip(styles.iter()) {
        let path_data = polygon_to_svg_path(poly, options);
        let entry = path_data_by_style.entry(style.clone()).or_insert_with(|| {
            order.push(style.clone());
            String::new()
        });
        if !entry.is_empty() {
            entry.push(' ');
        }
        entry.push_str(&path_data);
    }

    for style in order {
        let d = &path_data_by_style[&style];
        let fill_attr = style.fill.as_deref().unwrap_or("none");
        svg += &format!(
            r#"<path d="{}" fill="{}" fill-rule="evenodd""#,
            d, fill_attr
        );
        for (key, value) in &style.extra {
            // A key starting with `_` groups shapes without being written.
            //
            // Shapes are gathered into one `<path>` per distinct style, and
            // CorelDRAW opens one `<path>` as one object - so a key shared by
            // a sign's shapes and differing between signs is what makes each
            // sign import as a single object. `make_3dm_program.ps1` uses
            // `_obj` that way in ten places.
            //
            // It must not reach the file: CorelDRAW imports a shape carrying
            // an unknown `data-*` attribute as a LOCKED object. Filtering it
            // earlier (`FilterData`) would not do - the key has to still be
            // here, at grouping time, and gone by the time it is written.
            // Found and first patched by Angel on ASG1, 2026-11-11.
            if key.starts_with('_') {
                continue;
            }
            svg += &format!(r#" data-{}="{}""#, key, value);
        }
        if let Some(stroke) = &style.stroke {
            // No explicit width means a hairline, which is what a cut file
            // wants - the line marks a path, it doesn't have a thickness.
            let width = style.stroke_width.as_deref().unwrap_or("0.0005in");
            svg += &format!(r#" stroke="{}" stroke-width="{}""#, stroke, width);
        }
        svg += "/>";
    }

    svg += "</svg>";
    svg
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::LineString;

    /// A circle flattened the way a real tessellator working to `tolerance`
    /// leaves one. Picking a segment count by hand gives points further
    /// apart than the tolerance allows, which `arc_fit` now (rightly)
    /// refuses - see `arc_fit`'s `tessellated`.
    fn circle_at(radius: f64, tolerance: f64) -> Polygon<f64> {
        let stand_off = tolerance / 2.0 * 0.5;
        let step = 2.0 * (1.0 - stand_off / radius).acos();
        circle(radius, (std::f64::consts::TAU / step).ceil() as usize)
    }

    /// A tessellated circle at an explicit segment count.
    fn circle(radius: f64, segments: usize) -> Polygon<f64> {
        // `0..segments`, not `0..=segments`: `Polygon::new` closes the ring
        // itself, and `sin(TAU)` is -2.4e-16 rather than 0, so handing it a
        // point that is only nearly the first one gets both.
        let points: Vec<(f64, f64)> = (0..segments)
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / segments as f64;
                (radius * t.cos(), radius * t.sin())
            })
            .collect();
        Polygon::new(LineString::from(points), Vec::new())
    }

    fn square() -> Polygon<f64> {
        Polygon::new(
            LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)]),
            Vec::new(),
        )
    }

    #[test]
    fn without_curves_nothing_changes() {
        let path = ring_to_svg_path(&circle(1.0, 60).exterior().0, SvgOptions::default());
        assert!(!path.contains(" A "), "no arcs unless asked: {path}");
        assert_eq!(path.matches(" L ").count(), 60);
    }

    #[test]
    fn a_tessellated_circle_comes_back_as_curves() {
        let options = SvgOptions {
            decimals: Some(4),
            curves: Some(0.0001),
        };
        let path = ring_to_svg_path(&circle_at(1.0, 0.0001).exterior().0, options);
        let total = circle_at(1.0, 0.0001).exterior().0.len() - 1;
        let arcs = path.matches(" C ").count();
        let lines = path.matches(" L ").count();
        assert!((4..=32).contains(&arcs), "{total} segments became {arcs} curve(s)");
        assert!(lines <= 4, "{lines} lines left out of {total}");
        assert!(path.starts_with("M "), "{path}");
        assert!(path.ends_with(" Z"), "{path}");

    }

    #[test]
    fn a_square_has_no_curves_to_find() {
        let options = SvgOptions {
            decimals: Some(4),
            curves: Some(0.0001),
        };
        let with = ring_to_svg_path(&square().exterior().0, options);
        let without = ring_to_svg_path(&square().exterior().0, SvgOptions { curves: None, ..options });
        assert_eq!(with, without, "a square must survive arc fitting unchanged");
    }

    /// The reason arcs are worth emitting at all, stated as a test so a
    /// regression in the fitter shows up as a number rather than as a
    /// slightly bigger file nobody looks at.
    #[test]
    fn curves_are_what_makes_the_file_small() {
        let polygons = vec![circle_at(1.0, 0.0001)];
        let styles = vec![PathStyle::default()];
        let lines = polygons_to_svg_styled_with(
            &polygons,
            &styles,
            SvgOptions {
                decimals: Some(4),
                curves: None,
            },
        );
        let arcs = polygons_to_svg_styled_with(
            &polygons,
            &styles,
            SvgOptions {
                decimals: Some(4),
                curves: Some(0.0001),
            },
        );
        assert!(
            arcs.len() * 6 < lines.len(),
            "{} bytes against {} - the fit is not paying for itself",
            arcs.len(),
            lines.len()
        );
    }

    #[test]
    fn holes_are_fitted_too_and_stay_separate_subpaths() {
        let outer = circle_at(2.0, 0.0001);
        let polygon = Polygon::new(
            outer.exterior().clone(),
            vec![circle_at(1.0, 0.0001).exterior().clone()],
        );
        let path = polygon_to_svg_path(
            &polygon,
            SvgOptions {
                decimals: Some(4),
                curves: Some(0.0001),
            },
        );
        assert_eq!(path.matches(" Z").count(), 2, "two rings: {path}");
        assert_eq!(path.matches("M ").count(), 2, "two subpaths: {path}");
        assert!(path.contains(" C "), "the hole should be fitted too");
    }

    #[test]
    fn rounding_still_applies_to_a_curves_control_points() {
        let path = ring_to_svg_path(
            &circle_at(1.0, 0.0001).exterior().0,
            SvgOptions {
                decimals: Some(4),
                curves: Some(0.0001),
            },
        );
        for number in path.split_whitespace() {
            let Ok(value) = number.parse::<f64>() else {
                continue;
            };
            let places = number.split_once('.').map_or(0, |(_, rest)| rest.len());
            assert!(
                places <= 4,
                "{value} was written with {places} decimals: {path}"
            );
        }
    }

    /// `_obj` is how `make_3dm_program.ps1` makes each sign import as one
    /// object: the shapes of a sign share a value, different signs differ, and
    /// shapes are gathered one `<path>` per style. The key has to do that work
    /// and still not reach the file, because CorelDRAW locks any shape
    /// carrying an unknown `data-*`.
    #[test]
    fn an_underscore_key_groups_shapes_without_being_written() {
        let square = |x: f64| {
            geo::Polygon::new(
                geo::LineString::from(vec![(x, 0.0), (x + 1.0, 0.0), (x + 1.0, 1.0), (x, 1.0)]),
                vec![],
            )
        };
        let style = |obj: &str| PathStyle {
            fill: Some("red".into()),
            stroke: None,
            stroke_width: None,
            extra: vec![("_obj".to_string(), obj.to_string())],
        };

        let svg = polygons_to_svg_styled(
            &[square(0.0), square(2.0), square(4.0)],
            &[style("PO-1"), style("PO-1"), style("PO-2")],
        );

        assert!(
            !svg.contains("data-_"),
            "an underscore key must never reach the file: {svg}"
        );
        assert_eq!(
            svg.matches("<path").count(),
            2,
            "two shapes share PO-1 and merge; PO-2 is its own object: {svg}"
        );
    }

    /// The same keys without the underscore are written as before.
    #[test]
    fn an_ordinary_key_is_still_written() {
        let square = geo::Polygon::new(
            geo::LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]),
            vec![],
        );
        let svg = polygons_to_svg_styled(
            &[square],
            &[PathStyle {
                fill: Some("red".into()),
                stroke: None,
                stroke_width: None,
                extra: vec![("sign".to_string(), "ST 4A".to_string())],
            }],
        );
        assert!(svg.contains(r#"data-sign="ST 4A""#), "{svg}");
    }
}
