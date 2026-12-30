use dataviz_render_plan::{Layer, stacking};

fn stacked(layers: &[(&str, &str, f64)]) -> Option<Vec<usize>> {
    let layers: Vec<Layer<'_>> = layers
        .iter()
        .map(|&(id, parent, z)| Layer { id, parent, z })
        .collect();
    stacking(&layers)
}

#[test]
fn members_stack_inside_their_group() {
    for (layers, expected) in [
        (
            vec![
                ("top", "", 7000.0),
                ("b", "top", 1000.0),
                ("a", "top", 0.0),
                ("under", "", 3000.0),
                ("over", "", 8000.0),
            ],
            Some(vec![1, 3, 2, 0, 4]),
        ),
        (
            vec![
                ("card", "inner", 0.0),
                ("inner", "outer", 5000.0),
                ("text", "outer", 1000.0),
                ("outer", "", -1.0),
                ("page", "", 0.0),
            ],
            Some(vec![3, 2, 1, 0, 4]),
        ),
        (
            vec![
                ("g", "", 1.0),
                ("x", "g", 2.0),
                ("y", "g", 2.0),
                ("z", "", 1.0),
            ],
            Some(vec![0, 1, 2, 3]),
        ),
        (
            vec![
                ("a", "b", 1.0),
                ("b", "a", 0.0),
                ("c", "", 9.0),
                ("d", "d", 5.0),
            ],
            Some(vec![2, 1, 0, 3]),
        ),
        (vec![("a", "", 5.0), ("b", "gone", 1.0)], None),
        (vec![("", "", 5.0), ("", "", 1.0)], None),
        (vec![], None),
    ] {
        assert_eq!(stacked(&layers), expected, "{layers:?}");
    }
}
