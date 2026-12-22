//! Small, resolution-independent controls for the QuickShot workspace.
use egui::{pos2, Color32, Painter, Pos2, Rect, Shape, Stroke};

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Monitor,
    Spark,
    Layers,
    Shield,
    ShieldCheck,
    List,
    Pause,
    Play,
    Expand,
    Collapse,
    Mic,
    MicOff,
    Drive,
    Activity,
    Database,
    Circle,
    Cursor,
    Arrow,
    Trash,
    Send,
    Stop,
    Copy,
    Tree,
    Code,
    Puzzle,
    External,
    Browser,
    Flask,
    Google,
    Check,
    Warning,
    ChevronDown,
    EyeOff,
    Eye,
}

pub(super) fn draw(p: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    // A 24-unit canvas leaves space for the stroke inside the widget bounds.
    let k = size / 24.0;
    let at = |x: f32, y: f32| pos2(center.x + (x - 12.0) * k, center.y + (y - 12.0) * k);
    let rect = |l, t, r, b| Rect::from_min_max(at(l, t), at(r, b));
    let ink = Stroke::new((1.75 * k).max(1.15), color);
    let points = |v: &[(f32, f32)]| v.iter().map(|&(x, y)| at(x, y)).collect::<Vec<_>>();
    let line = |v: &[(f32, f32)]| {
        p.add(Shape::line(points(v), ink));
    };
    let outline = |v: &[(f32, f32)]| {
        p.add(Shape::closed_line(points(v), ink));
    };
    let fill = |v: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(points(v), color, Stroke::NONE));
    };
    let arc = |x: f32, y: f32, rx: f32, ry: f32, start: f32, end: f32, stroke: Stroke| {
        let n = ((end - start).abs() / 12.0).ceil() as usize;
        let path = (0..=n)
            .map(|i| {
                let a = (start + (end - start) * i as f32 / n as f32).to_radians();
                at(x + rx * a.cos(), y + ry * a.sin())
            })
            .collect();
        p.add(Shape::line(path, stroke));
    };

    match icon {
        Icon::Monitor => {
            p.rect_stroke(rect(1.5, 3.0, 22.5, 17.0), 1.6 * k, ink);
            line(&[(12., 17.), (12., 21.)]);
            line(&[(7., 21.), (17., 21.)]);
        }
        Icon::Spark => {
            // A fan fills the concave four-point star without internal seams.
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(center, color);
            let steps = 32;
            for i in 0..steps {
                let angle = i as f32 * std::f32::consts::TAU / steps as f32;
                let (s, c) = angle.sin_cos();
                mesh.colored_vertex(at(12. + 12. * c.powi(3), 12. + 12. * s.powi(3)), color);
            }
            for i in 1..=steps {
                mesh.add_triangle(0, i, i % steps + 1);
            }
            p.add(Shape::mesh(mesh));
        }
        Icon::Layers => {
            outline(&[(1.5, 7.), (12., 2.), (22.5, 7.), (12., 12.)]);
            for y in [12., 17.] {
                line(&[(1.5, y), (12., y + 5.), (22.5, y)]);
            }
        }
        Icon::Shield | Icon::ShieldCheck => {
            outline(&[
                (12., 1.5),
                (21., 5.),
                (21., 11.),
                (20.5, 14.5),
                (19., 17.4),
                (16., 20.),
                (12., 22.5),
                (8., 20.),
                (5., 17.4),
                (3.5, 14.5),
                (3., 11.),
                (3., 5.),
            ]);
            if matches!(icon, Icon::ShieldCheck) {
                line(&[(7.7, 11.5), (10.7, 14.5), (16.7, 8.2)]);
            }
        }
        Icon::List => {
            for y in [5., 12., 19.] {
                p.circle_filled(at(3., y), 1.5 * k, color);
                line(&[(7., y), (22., y)]);
            }
        }
        Icon::Pause => {
            for x in [5.5, 15.5] {
                p.rect_stroke(rect(x, 3.5, x + 3., 20.5), 0.65 * k, ink);
            }
        }
        Icon::Play => fill(&[(5., 2.), (21., 12.), (5., 22.)]),
        Icon::Expand | Icon::Collapse => {
            let (a, b) = if matches!(icon, Icon::Expand) {
                (2.5, 9.)
            } else {
                (9., 2.5)
            };
            for x in [1., -1.] {
                for y in [1., -1.] {
                    let sx = |v: f32| 12. + x * (12. - v);
                    let sy = |v: f32| 12. + y * (12. - v);
                    line(&[(sx(b), sy(a)), (sx(a), sy(a)), (sx(a), sy(b))]);
                }
            }
        }
        Icon::Mic | Icon::MicOff => {
            if matches!(icon, Icon::Mic) {
                p.rect_stroke(rect(8.5, 1.5, 15.5, 14.), 3.5 * k, ink);
                arc(12., 10.5, 7., 7., 0., 180., ink);
                line(&[(19., 8.5), (19., 10.5)]);
            } else {
                line(&[(1.5, 1.5), (22.5, 22.5)]);
                arc(12., 5., 3.5, 3.5, 180., 360., ink);
                line(&[(15.5, 5.), (15.5, 11.)]);
                arc(12., 10.5, 3.5, 3.5, 67., 180., ink);
                line(&[(8.5, 10.5), (8.5, 8.5)]);
                arc(12., 10.5, 7., 7., 45., 180., ink);
                arc(12., 10.5, 7., 7., -12., 23., ink);
            }
            line(&[(5., 8.5), (5., 10.5)]);
            line(&[(12., 17.5), (12., 22.)]);
            line(&[(8., 22.), (16., 22.)]);
        }
        Icon::Drive => {
            p.rect_stroke(rect(1.5, 13., 22.5, 20.5), 1.8 * k, ink);
            line(&[
                (1.5, 14.),
                (4.5, 4.),
                (5.5, 3.5),
                (18.5, 3.5),
                (19.5, 4.),
                (22.5, 14.),
            ]);
            for x in [6., 10.] {
                p.circle_filled(at(x, 16.75), 1.1 * k, color);
            }
        }
        Icon::Activity => line(&[
            (0., 12.),
            (6., 12.),
            (8., 9.),
            (10., 22.),
            (14., 2.),
            (16., 15.),
            (18., 12.),
            (24., 12.),
        ]),
        Icon::Database => {
            arc(12., 5., 9., 3.5, 0., 360., ink);
            for y in [12., 19.] {
                arc(12., y, 9., 3.5, 0., 180., ink);
            }
            for x in [3., 21.] {
                line(&[(x, 5.), (x, 19.)]);
            }
        }
        Icon::Circle => {
            p.circle_stroke(center, 10. * k, ink);
        }
        Icon::Cursor => outline(&[
            (4., 2.),
            (20., 15.),
            (13., 15.),
            (16.5, 21.),
            (13., 22.5),
            (9.5, 16.),
            (4., 21.),
        ]),
        Icon::Arrow => {
            line(&[(2.5, 21.5), (21., 3.)]);
            line(&[(9., 3.), (21., 3.), (21., 15.)]);
        }
        Icon::Trash => {
            line(&[(2., 5.5), (22., 5.5)]);
            line(&[(8., 5.5), (8., 2.), (16., 2.), (16., 5.5)]);
            line(&[
                (5., 5.5),
                (6., 21.),
                (7., 22.),
                (17., 22.),
                (18., 21.),
                (19., 5.5),
            ]);
            for x in [10., 14.] {
                line(&[(x, 9.), (x, 18.)]);
            }
        }
        Icon::Send => {
            fill(&[(1.5, 2.), (23., 12.), (14., 12.), (4.5, 10.)]);
            fill(&[(1.5, 22.), (4.5, 14.), (14., 12.), (23., 12.)]);
        }
        Icon::Stop => {
            p.rect_filled(rect(3., 3., 21., 21.), 2. * k, color);
        }
        Icon::Copy => {
            outline(&[(4., 2.), (14., 2.), (20., 8.), (20., 22.), (4., 22.)]);
            line(&[(14., 2.), (14., 8.), (20., 8.)]);
        }
        Icon::Tree => {
            for (x, y) in [(12., 4.), (4., 20.), (20., 20.)] {
                p.circle_stroke(at(x, y), 3. * k, ink);
            }
            line(&[(12., 7.), (12., 12.)]);
            line(&[
                (4., 17.),
                (4., 13.),
                (5., 12.),
                (19., 12.),
                (20., 13.),
                (20., 17.),
            ]);
        }
        Icon::Code => {
            line(&[(7., 6.), (1., 12.), (7., 18.)]);
            line(&[(17., 6.), (23., 12.), (17., 18.)]);
            line(&[(14., 2.), (10., 22.)]);
        }
        Icon::Puzzle => {
            line(&[(8., 5.), (3., 5.), (3., 10.)]);
            arc(3., 13., 3., 3., -90., 90., ink);
            line(&[(3., 16.), (3., 22.), (8., 22.)]);
            arc(11., 22., 3., 3., 180., 360., ink);
            line(&[(14., 22.), (19., 22.), (19., 16.)]);
            arc(19., 13., 3., 3., -90., 90., ink);
            line(&[(19., 10.), (19., 5.), (14., 5.)]);
            arc(11., 5., 3., 3., 180., 360., ink);
        }
        Icon::External => {
            line(&[
                (10., 4.),
                (4., 4.),
                (3., 5.),
                (3., 20.),
                (4., 21.),
                (19., 21.),
                (20., 20.),
                (20., 14.),
            ]);
            line(&[(11., 13.), (21., 3.)]);
            line(&[(13., 3.), (21., 3.), (21., 11.)]);
        }
        Icon::Browser => {
            p.rect_stroke(rect(1.5, 3., 22.5, 21.), 2. * k, ink);
            line(&[(1.5, 8.5), (22.5, 8.5)]);
            p.circle_filled(at(5., 5.75), 0.95 * k, color);
        }
        Icon::Flask => {
            let blue = Color32::from_rgb(126, 161, 255);
            let outline = Stroke::new(ink.width, blue);
            p.line_segment([at(7., 2.), at(17., 2.)], outline);
            p.add(Shape::line(
                points(&[
                    (9., 2.),
                    (9., 9.),
                    (2.8, 19.5),
                    (3., 21.),
                    (4., 22.),
                    (20., 22.),
                    (21., 21.),
                    (21.2, 19.5),
                    (15., 9.),
                    (15., 2.),
                ]),
                outline,
            ));
            p.line_segment([at(6., 14.), at(18., 14.)], outline);
        }
        Icon::Google => {
            let blue = Color32::from_rgb(66, 133, 244);
            for (a, b, c) in [
                (-144., -44., Color32::from_rgb(234, 67, 53)),
                (144., 216., Color32::from_rgb(251, 188, 5)),
                (41., 144., Color32::from_rgb(52, 168, 83)),
                (0., 41., blue),
            ] {
                arc(12., 12., 9., 9., a, b, Stroke::new(4.6 * k, c));
            }
            p.rect_filled(rect(12., 10., 23.25, 14.35), 0., blue);
        }
        Icon::Check => line(&[(4., 12.), (9., 17.), (20., 6.)]),
        Icon::Warning => {
            outline(&[(12., 2.), (23., 21.), (1., 21.)]);
            line(&[(12., 8.), (12., 14.)]);
            p.circle_filled(at(12., 17.), 1.1 * k, color);
        }
        Icon::ChevronDown => line(&[(4., 8.), (12., 16.), (20., 8.)]),
        Icon::Eye | Icon::EyeOff => {
            if matches!(icon, Icon::Eye) {
                outline(&[
                    (1., 12.),
                    (4., 8.),
                    (8., 5.),
                    (12., 4.),
                    (16., 5.),
                    (20., 8.),
                    (23., 12.),
                    (20., 16.),
                    (16., 19.),
                    (12., 20.),
                    (8., 19.),
                    (4., 16.),
                ]);
                p.circle_stroke(center, 3.5 * k, ink);
            } else {
                line(&[(2., 2.), (22., 22.)]);
                line(&[
                    (6., 6.),
                    (4., 8.),
                    (1., 12.),
                    (4., 16.),
                    (8., 19.),
                    (12., 20.),
                    (16., 19.),
                    (18., 18.),
                ]);
                line(&[
                    (9., 4.75),
                    (12., 4.),
                    (16., 5.),
                    (20., 8.),
                    (23., 12.),
                    (20., 16.),
                ]);
                arc(12., 12., 3.5, 3.5, 45., 225., ink);
            }
        }
    }
}
