use std::cmp::Ordering;
use std::collections::HashMap;

pub struct Layer<'a> {
    pub id: &'a str,
    pub parent: &'a str,
    pub z: f64,
}

pub fn stacking(layers: &[Layer<'_>]) -> Option<Vec<usize>> {
    let places: HashMap<&str, usize> = layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| !layer.id.is_empty())
        .map(|(place, layer)| (layer.id, place))
        .collect();
    let parents: Vec<Option<usize>> = layers
        .iter()
        .map(|layer| places.get(layer.parent).copied())
        .collect();
    if parents.iter().all(Option::is_none) {
        return None;
    }
    let mut pending: Vec<usize> = (0..layers.len()).collect();
    pending.sort_by(|a, b| {
        layers[*b]
            .z
            .partial_cmp(&layers[*a].z)
            .unwrap_or(Ordering::Equal)
            .then(b.cmp(a))
    });
    let mut members = vec![Vec::new(); layers.len()];
    let mut outer = Vec::new();
    for &place in &pending {
        match parents[place] {
            Some(parent) => members[parent].push(place),
            None => outer.push(place),
        }
    }
    pending.append(&mut outer);
    let mut order = vec![None; layers.len()];
    let mut next = 0;
    while let Some(place) = pending.pop() {
        if order[place].is_some() {
            continue;
        }
        order[place] = Some(next);
        next += 1;
        pending.append(&mut members[place]);
    }
    order.into_iter().collect()
}
