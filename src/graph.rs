use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::index::LinkIndex;

const MAX_NODES: usize = 36;

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedNode {
    pub path: PathBuf,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    pub from: usize,
    pub to: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphLayout {
    pub nodes: Vec<PlacedNode>,
    pub edges: Vec<GraphEdge>,
}

impl GraphLayout {
    pub fn hit(&self, x: f64, y: f64) -> Option<&PlacedNode> {
        self.nodes
            .iter()
            .filter(|node| dist(node.x, node.y, x, y) <= 22.0)
            .min_by(|a, b| {
                dist(a.x, a.y, x, y)
                    .partial_cmp(&dist(b.x, b.y, x, y))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }
}

pub fn layout(index: &LinkIndex, current: Option<&Path>, width: f64, height: f64) -> GraphLayout {
    let paths = select_nodes(index, current);
    let current_path = current.map(Path::to_path_buf);
    let mut nodes = Vec::with_capacity(paths.len());
    let cx = width / 2.0;
    let cy = height / 2.0;
    let radius = (width.min(height) / 2.0 - 40.0).max(24.0);
    let center_current = current_path
        .as_ref()
        .is_some_and(|path| paths.first() == Some(path))
        && paths.len() > 1;
    let ring = if center_current {
        paths.len() - 1
    } else {
        paths.len()
    };
    for (index, path) in paths.iter().enumerate() {
        let is_current = current_path.as_ref() == Some(path);
        let (x, y) = if center_current && index == 0 {
            (cx, cy)
        } else {
            let slot = if center_current { index - 1 } else { index };
            let denom = ring.max(1) as f64;
            let angle = slot as f64 / denom * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
            (cx + radius * angle.cos(), cy + radius * angle.sin())
        };
        nodes.push(PlacedNode {
            path: path.clone(),
            label: label_of(path),
            x,
            y,
            current: is_current,
        });
    }
    let places: HashMap<&Path, usize> = paths
        .iter()
        .enumerate()
        .map(|(at, path)| (path.as_path(), at))
        .collect();
    let mut edges = Vec::new();
    for (from, path) in paths.iter().enumerate() {
        for target in index.outgoing_of(path) {
            if let Some(&to) = places.get(target.as_path()).filter(|to| **to != from) {
                edges.push(GraphEdge { from, to });
            }
        }
    }
    GraphLayout { nodes, edges }
}

/// Текущий файл всегда первый, дальше до `MAX_NODES - 1` соседей: больше
/// связей — раньше, при равенстве по пути. Без соседей — самые связанные
/// файлы пространства. Порядок не зависит от обхода HashMap, так что граф
/// не перескакивает между переиндексациями.
fn select_nodes(index: &LinkIndex, current: Option<&Path>) -> Vec<PathBuf> {
    // Байты сравниваются намного быстрее путей по частям; полное сравнение —
    // только если так не нашлось.
    let current = current.filter(|path| {
        let bytes = path.as_os_str();
        index.files.iter().any(|file| file.as_os_str() == bytes)
            || index.files.iter().any(|file| file == path)
    });
    let mut chosen = Vec::new();
    chosen.extend(current.map(Path::to_path_buf));
    let mut busiest = Busiest::new(MAX_NODES - chosen.len());
    let mut alone = true;
    if let Some(path) = current {
        let (outgoing, incoming) = (index.outgoing_of(path), index.incoming_of(path));
        let mut seen = HashSet::new();
        for near in outgoing.iter().chain(incoming) {
            if near != path && seen.insert(near) {
                alone = false;
                busiest.offer(degree(index, near), near);
            }
        }
    }
    if alone {
        // Степень узла — его исходящие плюс входящие: `incoming` хранит те же
        // связи с другого конца. Второй конец ищется, только если узел ещё
        // может попасть в отбор: поиск по пути — самое дорогое здесь.
        let most = index.outgoing.values().map(Vec::len).max().unwrap_or(0);
        for (path, sources) in &index.incoming {
            if sources.len() + most >= busiest.floor() && current != Some(path) {
                let outgoing = index.outgoing.get(path).map_or(0, Vec::len);
                busiest.offer(sources.len() + outgoing, path);
            }
        }
        for (path, targets) in &index.outgoing {
            if targets.len() >= busiest.floor()
                && current != Some(path)
                && !index.incoming.contains_key(path)
            {
                busiest.offer(targets.len(), path);
            }
        }
    }
    chosen.extend(busiest.into_paths());
    chosen
}

fn degree(index: &LinkIndex, path: &Path) -> usize {
    index.outgoing_of(path).len() + index.incoming_of(path).len()
}

/// Самые связанные узлы, при равенстве — первые по пути. Держит не больше
/// `room`, так что пространство не сортируется целиком.
struct Busiest<'a> {
    room: usize,
    /// Сверху худший из отобранных.
    heap: BinaryHeap<(Reverse<usize>, &'a Path)>,
}

impl<'a> Busiest<'a> {
    fn new(room: usize) -> Self {
        Self {
            room,
            heap: BinaryHeap::with_capacity(room + 1),
        }
    }

    /// Узел с меньшей степенью в отбор уже не войдёт.
    fn floor(&self) -> usize {
        let worst = self.heap.peek().filter(|_| self.heap.len() == self.room);
        worst.map_or(0, |(degree, _)| degree.0)
    }

    fn offer(&mut self, degree: usize, path: &'a Path) {
        let node = (Reverse(degree), path);
        if self.heap.len() < self.room {
            self.heap.push(node);
        } else if let Some(mut worst) = self.heap.peek_mut().filter(|worst| node < **worst) {
            *worst = node;
        }
    }

    fn into_paths(self) -> impl Iterator<Item = PathBuf> + 'a {
        let nodes = self.heap.into_sorted_vec();
        nodes.into_iter().map(|(_, path)| path.to_path_buf())
    }
}

fn label_of(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("файл");
    let mut label: String = stem.chars().take(18).collect();
    if stem.chars().count() > 18 {
        label.push('…');
    }
    label
}

fn dist(x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let dx = x1 - x2;
    let dy = y1 - y2;
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_file_sits_in_the_center() {
        let mut index = LinkIndex::default();
        let a = PathBuf::from("/repo/a.md");
        let b = PathBuf::from("/repo/b.md");
        index.files = vec![a.clone(), b.clone()];
        index.outgoing.insert(a.clone(), vec![b.clone()]);
        index.incoming.insert(b.clone(), vec![a.clone()]);
        let layout = layout(&index, Some(&a), 400.0, 300.0);
        assert_eq!(layout.nodes[0].path, a);
        assert!((layout.nodes[0].x - 200.0).abs() < 0.1);
        assert!((layout.nodes[0].y - 150.0).abs() < 0.1);
        assert_eq!(layout.edges.len(), 1);
        assert!(layout.hit(200.0, 150.0).unwrap().current);
    }

    #[test]
    fn current_file_stays_among_many_neighbours() {
        let mut index = LinkIndex::default();
        let current = PathBuf::from("/repo/яблоко.md");
        let hub = PathBuf::from("/repo/хаб.md");
        let mut files = vec![current.clone(), hub.clone()];
        let mut targets = Vec::new();
        for n in 0..60 {
            let path = PathBuf::from(format!("/repo/заметка {n:02}.md"));
            files.push(path.clone());
            targets.push(path);
        }
        targets.push(hub.clone());
        index.set_file_outgoing(&hub, vec![current.clone()]);
        index.set_file_outgoing(&current, targets);
        index.files = files;
        let first = select_nodes(&index, Some(&current));
        assert_eq!(first.len(), MAX_NODES);
        assert_eq!(first[0], current);
        // У хаба две связи, у остальных по одной: он первый из соседей.
        assert_eq!(first[1], hub);
        assert_eq!(first[2], PathBuf::from("/repo/заметка 00.md"));
        for _ in 0..5 {
            assert_eq!(select_nodes(&index.clone(), Some(&current)), first);
        }
    }

    #[test]
    fn unlinked_current_file_comes_first_then_busiest() {
        let mut index = LinkIndex::default();
        let lonely = PathBuf::from("/repo/я одна.md");
        let a = PathBuf::from("/repo/а.md");
        let b = PathBuf::from("/repo/б.md");
        let c = PathBuf::from("/repo/в.md");
        let d = PathBuf::from("/repo/г.md");
        index.files = vec![lonely.clone(), a.clone(), b.clone(), c.clone(), d.clone()];
        // Связей: б — 3, а и в — по 2, г — 1.
        index.set_file_outgoing(&a, vec![b.clone(), c.clone()]);
        index.set_file_outgoing(&c, vec![b.clone()]);
        index.set_file_outgoing(&d, vec![b.clone()]);
        let nodes = select_nodes(&index, Some(&lonely));
        assert_eq!(
            nodes,
            vec![lonely, b.clone(), a.clone(), c.clone(), d.clone()]
        );
        let nodes = select_nodes(&index, None);
        assert_eq!(nodes, vec![b, a, c, d]);
    }
}
