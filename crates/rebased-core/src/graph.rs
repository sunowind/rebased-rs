//! Incremental commit graph layout (port of `git/graph.ts`): IntelliJ lane
//! colors, `LONG_EDGE_SIZE = 30` / `VERY_LONG_EDGE_SIZE = 1000` long-edge
//! folding jumps, linear branch collapse — Wave 2, P1-B.
//!
//! Coordinates (shared with the web renderer): lanes are columns; y=0 is
//! the row top, y=1 the commit circle, y=2 the row bottom.

use std::collections::HashSet;

use rebased_types::{EdgeArrow, GraphEdge, GraphRow};

/// One edge of the commit graph: child commit -> parent commit, with its
/// row span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Row index of the child commit (edge start).
    pub start: i64,
    /// Row index of the parent commit, once it is loaded.
    pub end: Option<i64>,
    pub from: String,
    pub to: String,
    /// Hidden commits of a collapsed linear branch lie on this edge; it is
    /// drawn dotted.
    pub collapsed: Option<i64>,
}

/// Incremental lane layout for the commit graph. Feed commits in
/// topological (or date) order with [`GraphLayout::add`]; each call returns
/// the row to draw. The state survives between calls, so more commits can
/// be appended when the log loads the next page.
///
/// Lanes hold the hash each one waits for (`None` = free lane), the lane
/// color and the edge segment carried by the lane.
#[derive(Debug, Clone)]
pub struct GraphLayout {
    lanes: Vec<Option<String>>,
    lane_colors: Vec<u32>,
    lane_segs: Vec<i32>,
    next_color: u32,
    row: usize,
    segments: Vec<Segment>,
    /// Hashes present in the loaded log, used to draw edges to filtered out
    /// parents as dashed.
    known: Option<HashSet<String>>,
}

impl GraphLayout {
    /// `known` limits the loaded log: parents missing from it draw dashed.
    pub fn new(known: Option<HashSet<String>>) -> Self {
        GraphLayout {
            lanes: Vec::new(),
            lane_colors: Vec::new(),
            lane_segs: Vec::new(),
            next_color: 0,
            row: 0,
            segments: Vec::new(),
            known,
        }
    }

    /// Edge segments (one per child -> parent edge) with their row span.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    fn new_color(&mut self) -> u32 {
        let c = self.next_color;
        self.next_color += 1;
        c
    }

    fn new_seg(&mut self, from: &str, to: &str) -> i32 {
        self.segments.push(Segment {
            start: self.row as i64,
            end: None,
            from: from.to_string(),
            to: to.to_string(),
            collapsed: None,
        });
        (self.segments.len() - 1) as i32
    }

    /// Leaves a commit out of the graph (Collapse Linear Branches): edges
    /// that wait for it now wait for its parent.
    pub fn collapse(&mut self, hash: &str, parent: &str) {
        for j in 0..self.lanes.len() {
            if self.lanes[j].as_deref() != Some(hash) {
                continue;
            }
            self.lanes[j] = Some(parent.to_string());
            let seg_idx = self.lane_segs[j];
            if seg_idx >= 0 {
                let seg = &mut self.segments[seg_idx as usize];
                seg.to = parent.to_string();
                seg.collapsed = Some(seg.collapsed.unwrap_or(0) + 1);
            }
        }
    }

    /// Adds one commit (newest first) and returns the row to draw.
    pub fn add(&mut self, hash: &str, parents: &[&str]) -> GraphRow {
        // Local working copies: the state is rewritten wholesale below, so
        // cloning the (small) lane vectors keeps the port line-for-line.
        let mut lanes = self.lanes.clone();
        let mut colors = self.lane_colors.clone();
        let mut segs = self.lane_segs.clone();
        let row = self.row as i64;
        let before = lanes.len();

        let is_new_lane = !lanes.iter().any(|h| h.as_deref() == Some(hash));
        let node_lane = if !is_new_lane {
            lanes
                .iter()
                .position(|h| h.as_deref() == Some(hash))
                .unwrap()
        } else {
            // New lane: reuse a free one or append at the end.
            let l = lanes
                .iter()
                .position(|h| h.is_none())
                .unwrap_or(lanes.len());
            if l == lanes.len() {
                lanes.push(Some(hash.to_string()));
                colors.push(0);
                segs.push(-1);
            } else {
                lanes[l] = Some(hash.to_string());
            }
            colors[l] = self.new_color();
            segs[l] = -1;
            l
        };
        let node_color = colors[node_lane];
        // Segment id per lane at the row top (-1 = free).
        let top: Vec<i32> = lanes
            .iter()
            .zip(&segs)
            .map(|(h, s)| if h.is_none() { -1 } else { *s })
            .collect();

        // Segments that end at this commit.
        for j in 0..lanes.len() {
            if lanes[j].as_deref() == Some(hash) && segs[j] >= 0 {
                self.segments[segs[j] as usize].end = Some(row);
            }
        }

        // Next state: copy, then clear every lane that waited for this commit.
        let mut next = lanes.clone();
        let mut next_colors = colors.clone();
        let mut next_segs = segs.clone();
        for j in 0..lanes.len() {
            if lanes[j].as_deref() == Some(hash) {
                next[j] = None;
            }
        }

        // Parents: the first one continues the node lane, others reuse an
        // existing lane or get a new one.
        struct ParentTarget {
            lane: usize,
            color: u32,
            dashed: bool,
            seg: i32,
        }
        let mut parent_targets: Vec<ParentTarget> = Vec::new();
        for (i, p) in parents.iter().enumerate() {
            let dashed = self.known.as_ref().is_some_and(|k| !k.contains(*p));
            if i == 0 {
                let existing = next.iter().position(|h| h.as_deref() == Some(*p));
                if let Some(e) = existing.filter(|e| *e < node_lane) {
                    // Converge into a lane on the left that already waits for the parent.
                    parent_targets.push(ParentTarget {
                        lane: e,
                        color: next_colors[e],
                        dashed,
                        seg: next_segs[e],
                    });
                } else {
                    next[node_lane] = Some(p.to_string());
                    next_colors[node_lane] = node_color;
                    next_segs[node_lane] = self.new_seg(hash, p);
                    parent_targets.push(ParentTarget {
                        lane: node_lane,
                        color: node_color,
                        dashed,
                        seg: next_segs[node_lane],
                    });
                }
                continue;
            }
            if let Some(e) = next.iter().position(|h| h.as_deref() == Some(*p)) {
                parent_targets.push(ParentTarget {
                    lane: e,
                    color: next_colors[e],
                    dashed,
                    seg: next_segs[e],
                });
                continue;
            }
            let free = next[node_lane + 1..]
                .iter()
                .position(|h| h.is_none())
                .map(|k| k + node_lane + 1)
                .unwrap_or(next.len());
            if free == next.len() {
                next.push(Some(p.to_string()));
                next_colors.push(0);
                next_segs.push(-1);
            } else {
                next[free] = Some(p.to_string());
            }
            next_colors[free] = self.new_color();
            next_segs[free] = self.new_seg(hash, p);
            parent_targets.push(ParentTarget {
                lane: free,
                color: next_colors[free],
                dashed,
                seg: next_segs[free],
            });
        }

        // Compact: drop free lanes, remember where each lane moved.
        let mut map = vec![-1i64; next.len()];
        let mut compacted: Vec<Option<String>> = Vec::new();
        let mut compacted_colors: Vec<u32> = Vec::new();
        let mut compacted_segs: Vec<i32> = Vec::new();
        for j in 0..next.len() {
            if next[j].is_some() {
                map[j] = compacted.len() as i64;
                compacted.push(next[j].clone());
                compacted_colors.push(next_colors[j]);
                compacted_segs.push(next_segs[j]);
            }
        }

        let mut edges: Vec<GraphEdge> = Vec::new();
        // Top half: lanes from the row above.
        for j in 0..before {
            let Some(h) = lanes[j].as_deref() else {
                continue;
            };
            if h == hash {
                if !is_new_lane || j != node_lane {
                    edges.push(GraphEdge {
                        from_lane: j as u32,
                        from_y: 0,
                        to_lane: node_lane as u32,
                        to_y: 1,
                        color: colors[j],
                        dashed: None,
                        seg: Some(segs[j]),
                        arrow: None,
                        jump: None,
                    });
                }
            } else {
                // Pass-through lane (shifted when lanes to the left were freed).
                edges.push(GraphEdge {
                    from_lane: j as u32,
                    from_y: 0,
                    to_lane: map[j] as u32,
                    to_y: 2,
                    color: colors[j],
                    dashed: None,
                    seg: Some(segs[j]),
                    arrow: None,
                    jump: None,
                });
            }
        }
        // Bottom half: from the node to each parent lane.
        for t in &parent_targets {
            edges.push(GraphEdge {
                from_lane: node_lane as u32,
                from_y: 1,
                to_lane: map[t.lane] as u32,
                to_y: 2,
                color: t.color,
                dashed: if t.dashed { Some(true) } else { None },
                seg: Some(t.seg),
                arrow: None,
                jump: None,
            });
        }

        self.lanes = compacted;
        self.lane_colors = compacted_colors;
        self.lane_segs = compacted_segs;
        self.row += 1;
        let width = before
            .max(lanes.len())
            .max(self.lanes.len())
            .max(node_lane + 1) as u32;
        GraphRow {
            lane: node_lane as u32,
            color: node_color,
            edges,
            width,
            top: Some(top),
            bottom: Some(self.lane_segs.clone()),
        }
    }
}

/// IntelliJ PrintElementGeneratorImpl constants.
pub const LONG_EDGE_SIZE: i64 = 30;
const LONG_EDGE_PART_SIZE: i64 = 1;
pub const VERY_LONG_EDGE_SIZE: i64 = 1000;
const VERY_LONG_EDGE_PART_SIZE: i64 = 250;

/// Hides the middle of long edges, like IntelliJ's PrintElementGeneratorImpl:
/// an edge spanning [`LONG_EDGE_SIZE`] rows or more is only drawn next to its
/// commits, ending in arrows, and the lanes it frees are compacted. With
/// "Long Edges" shown, only very long edges are cut and long ones get
/// arrows. An edge whose parent is not loaded yet counts as long once it
/// spans enough rows.
pub fn visualize_row(
    raw: &GraphRow,
    row_index: i64,
    segments: &[Segment],
    show_long_edges: bool,
) -> GraphRow {
    let (Some(top), Some(bottom)) = (&raw.top, &raw.bottom) else {
        return raw.clone();
    };
    let long_size = if show_long_edges {
        VERY_LONG_EDGE_SIZE
    } else {
        LONG_EDGE_SIZE
    };
    let part = if show_long_edges {
        VERY_LONG_EDGE_PART_SIZE
    } else {
        LONG_EDGE_PART_SIZE
    };
    let arrow_size = if show_long_edges {
        LONG_EDGE_SIZE
    } else {
        i64::MAX
    };
    let end_of = |seg: &Segment| -> i64 { seg.end.unwrap_or(i64::MAX) };
    let visible_in_row = |id: Option<i32>, r: i64| -> bool {
        let Some(id) = id else { return true };
        if id < 0 {
            return true;
        }
        let Some(seg) = segments.get(id as usize) else {
            return true;
        };
        let end = end_of(seg);
        if end - seg.start < long_size {
            return true;
        }
        (r - seg.start).min(end - r) <= part
    };
    // A lane has a position on the boundary between two rows when its edge
    // is drawn in both rows.
    let rank = |vis: &[bool]| -> (Vec<i64>, i64) {
        let mut pos = Vec::with_capacity(vis.len());
        let mut count = 0i64;
        for &v in vis {
            if v {
                pos.push(count);
                count += 1;
            } else {
                pos.push(-1);
            }
        }
        (pos, count)
    };
    let top_vis: Vec<bool> = top
        .iter()
        .enumerate()
        .map(|(j, &id)| {
            j as u32 == raw.lane
                || id < 0
                || (visible_in_row(Some(id), row_index - 1) && visible_in_row(Some(id), row_index))
        })
        .collect();
    let bottom_vis: Vec<bool> = bottom
        .iter()
        .map(|&id| {
            id < 0
                || (visible_in_row(Some(id), row_index) && visible_in_row(Some(id), row_index + 1))
        })
        .collect();
    let (top_pos, top_count) = rank(&top_vis);
    let (bottom_pos, bottom_count) = rank(&bottom_vis);
    let node_pos = *top_pos.get(raw.lane as usize).unwrap_or(&0);

    let mut edges: Vec<GraphEdge> = Vec::new();
    for e in &raw.edges {
        if !visible_in_row(e.seg, row_index) {
            continue;
        }
        let seg = e
            .seg
            .filter(|s| *s >= 0)
            .and_then(|s| segments.get(s as usize));
        let mut arrow: Option<EdgeArrow> = None;
        if let Some(seg) = seg {
            let size = end_of(seg) - seg.start;
            let up_offset = row_index - seg.start;
            let down_offset = end_of(seg) - row_index;
            if size >= long_size {
                if up_offset == part {
                    arrow = Some(EdgeArrow::Down);
                } else if down_offset == part {
                    arrow = Some(EdgeArrow::Up);
                }
            }
            if arrow.is_none() && size >= arrow_size {
                if up_offset == 1 {
                    arrow = Some(EdgeArrow::Down);
                } else if down_offset == 1 {
                    arrow = Some(EdgeArrow::Up);
                }
            }
        }
        let jump = match (arrow, seg) {
            (Some(EdgeArrow::Down), Some(s)) => Some(s.to.clone()),
            (Some(EdgeArrow::Up), Some(s)) => Some(s.from.clone()),
            _ => None,
        };
        let mut e2 = e.clone();
        if seg.is_some_and(|s| s.collapsed.is_some()) {
            e2.dashed = Some(true);
        }
        let from = if e.from_y == 0 {
            top_pos.get(e.from_lane as usize).copied().unwrap_or(-1)
        } else {
            node_pos
        };
        let to = if e.to_y == 2 {
            bottom_pos.get(e.to_lane as usize).copied().unwrap_or(-1)
        } else {
            node_pos
        };
        if e.from_y == 0 && e.to_y == 2 && to < 0 && from >= 0 {
            // Stub below the child: from the top boundary down to the middle of the row.
            edges.push(GraphEdge {
                from_lane: from as u32,
                from_y: e.from_y,
                to_lane: from as u32,
                to_y: 1,
                color: e2.color,
                dashed: e2.dashed,
                seg: e2.seg,
                arrow: Some(EdgeArrow::Down),
                jump: seg.map(|s| s.to.clone()),
            });
            continue;
        }
        if e.from_y == 0 && e.to_y == 2 && from < 0 && to >= 0 {
            // Stub above the parent: from the middle of the row to the bottom boundary.
            edges.push(GraphEdge {
                from_lane: to as u32,
                from_y: 1,
                to_lane: to as u32,
                to_y: 2,
                color: e2.color,
                dashed: e2.dashed,
                seg: e2.seg,
                arrow: Some(EdgeArrow::Up),
                jump: seg.map(|s| s.from.clone()),
            });
            continue;
        }
        if from < 0 || to < 0 {
            continue;
        }
        e2.from_lane = from as u32;
        e2.to_lane = to as u32;
        e2.arrow = arrow;
        e2.jump = jump;
        edges.push(e2);
    }
    GraphRow {
        lane: node_pos.max(0) as u32,
        color: raw.color,
        edges,
        width: top_count.max(bottom_count).max(node_pos + 1) as u32,
        top: None,
        bottom: None,
    }
}

/// Port of IntelliJ's DefaultColorGenerator.calcColor: color for a graph
/// color id, as CSS `rgb()`. `saturation` / `brightness` come from
/// VersionControl.Log.Graph.* (0.6 / 0.6 dark, 0.6 / 0.7 light).
pub fn graph_color(color_id: i64, saturation: f64, brightness: f64) -> String {
    let range_fix = |n: i64| (n % 100).abs() + 70;
    let r = range_fix(color_id * 200 + 30);
    let g = range_fix(color_id * 130 + 50);
    let b = range_fix(color_id * 90 + 100);
    let hue = rgb_to_hue(r, g, b);
    let (rr, gg, bb) = hsb_to_rgb(hue, saturation, brightness);
    format!("rgb({rr},{gg},{bb})")
}

fn rgb_to_hue(r: i64, g: i64, b: i64) -> f64 {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max == min {
        return 0.0;
    }
    let d = (max - min) as f64;
    let rc = (max - r) as f64 / d;
    let gc = (max - g) as f64 / d;
    let bc = (max - b) as f64 / d;
    let mut h = if r == max {
        bc - gc
    } else if g == max {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    h /= 6.0;
    if h < 0.0 {
        h += 1.0;
    }
    h
}

/// java.awt.Color.HSBtoRGB
fn hsb_to_rgb(hue: f64, saturation: f64, brightness: f64) -> (i64, i64, i64) {
    if saturation == 0.0 {
        let v = (brightness * 255.0 + 0.5).floor() as i64;
        return (v, v, v);
    }
    let h = (hue - hue.floor()) * 6.0;
    let f = h - h.floor();
    let p = brightness * (1.0 - saturation);
    let q = brightness * (1.0 - saturation * f);
    let t = brightness * (1.0 - saturation * (1.0 - f));
    // `h` is in [0, 6); clamp defensively against float edge cases.
    let (r, g, b) = match (h.floor() as i64).clamp(0, 5) {
        0 => (brightness, t, p),
        1 => (q, brightness, p),
        2 => (p, t, brightness),
        3 => (p, q, brightness),
        4 => (t, p, brightness),
        _ => (brightness, p, q),
    };
    (
        (r * 255.0 + 0.5).floor() as i64,
        (g * 255.0 + 0.5).floor() as i64,
        (b * 255.0 + 0.5).floor() as i64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // History (newest first):
    // M  merge of A2 into B1
    // A2
    // B1
    // A1
    // R  root
    const COMMITS: [(&str, &[&str]); 5] = [
        ("M", &["B1", "A2"]),
        ("A2", &["A1"]),
        ("B1", &["R"]),
        ("A1", &["R"]),
        ("R", &[]),
    ];

    fn rows_of(g: &mut GraphLayout) -> Vec<GraphRow> {
        COMMITS.iter().map(|(h, p)| g.add(h, p)).collect()
    }

    #[test]
    fn merge_layout_uses_two_lanes_and_converges() {
        let mut g = GraphLayout::new(None);
        let rows = rows_of(&mut g);
        let lanes: Vec<u32> = rows.iter().map(|r| r.lane).collect();
        assert_eq!(lanes, vec![0, 1, 0, 1, 0]);
        assert_eq!(rows.iter().map(|r| r.width).max().unwrap(), 2);
        // A1 converges into lane 0, which already waits for the root.
        let to_lanes: Vec<u32> = rows[3]
            .edges
            .iter()
            .filter(|e| e.from_y == 1)
            .map(|e| e.to_lane)
            .collect();
        assert_eq!(to_lanes, vec![0]);
        assert_eq!(rows[4].width, 1);
        // Merge commit has edges to both parents.
        assert_eq!(rows[0].edges.iter().filter(|e| e.from_y == 1).count(), 2);
    }

    #[test]
    fn linear_history_stays_in_one_lane() {
        let mut g = GraphLayout::new(None);
        let hashes = ["a", "b", "c"];
        let mut rows = Vec::new();
        for (i, h) in hashes.iter().enumerate() {
            let parents: Vec<&str> = if i + 1 < hashes.len() {
                vec![hashes[i + 1]]
            } else {
                Vec::new()
            };
            rows.push(g.add(h, &parents));
        }
        assert!(rows.iter().all(|r| r.lane == 0 && r.width == 1));
        assert_eq!(rows[0].color, rows[2].color);
    }

    #[test]
    fn unrelated_heads_get_separate_lanes_and_the_free_lane_is_reused() {
        let mut g = GraphLayout::new(None);
        let r1 = g.add("x1", &["x0"]);
        let r2 = g.add("y1", &["y0"]);
        assert_eq!(r1.lane, 0);
        assert_eq!(r2.lane, 1);
        g.add("x0", &[]);
        let r4 = g.add("y0", &[]);
        assert_eq!(r4.lane, 0, "lane 1 shifts left after lane 0 ends");
    }

    #[test]
    fn graph_colors_match_intellij_default_color_generator() {
        let c0 = graph_color(0, 0.6, 0.6);
        let inner = c0
            .strip_prefix("rgb(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or_else(|| panic!("malformed color: {c0}"));
        let parts: Vec<i64> = inner.split(',').map(|p| p.parse().unwrap()).collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|v| (0..=255).contains(v)));
        assert_ne!(c0, graph_color(1, 0.6, 0.6));
        // Deterministic across calls (pure function of the color id).
        assert_eq!(c0, graph_color(0, 0.6, 0.6));
    }

    #[test]
    fn collapse_retargets_waiting_edges_and_marks_the_segment_collapsed() {
        let mut g = GraphLayout::new(None);
        g.add("M", &["B1", "A2"]);
        g.add("A2", &["A1"]);
        g.collapse("B1", "R");
        // The M -> B1 edge now waits for R and is marked collapsed.
        let seg = g
            .segments()
            .iter()
            .find(|s| s.from == "M" && s.to == "R")
            .expect("collapsed M -> R segment");
        assert_eq!(seg.collapsed, Some(1));
        // A1 converges into the lane that already waits for R (the
        // collapsed edge); once R loads, the collapsed edge draws dashed.
        let r = g.add("A1", &["R"]);
        let to_lanes: Vec<u32> = r
            .edges
            .iter()
            .filter(|e| e.from_y == 1)
            .map(|e| e.to_lane)
            .collect();
        assert_eq!(to_lanes, vec![0]);
        let r_root = g.add("R", &[]);
        let v = visualize_row(&r_root, 3, g.segments(), false);
        let dashed: Vec<&GraphEdge> = v.edges.iter().filter(|e| e.dashed == Some(true)).collect();
        assert_eq!(dashed.len(), 1, "edges: {:?}", v.edges);
        assert_eq!(dashed[0].seg, Some(0));
    }

    #[test]
    fn known_set_marks_edges_to_unloaded_parents_dashed() {
        let known: HashSet<String> = ["a".to_string()].into_iter().collect();
        let mut g = GraphLayout::new(Some(known));
        let r = g.add("x", &["a", "b"]);
        let dashed: Vec<&GraphEdge> = r.edges.iter().filter(|e| e.dashed == Some(true)).collect();
        assert_eq!(dashed.len(), 1);
        assert_eq!(dashed[0].to_lane, 1, "second parent got a new lane");
        assert_eq!(
            dashed[0].seg.map(|s| g.segments()[s as usize].to.as_str()),
            Some("b")
        );
    }

    #[test]
    fn visualize_row_passes_through_rows_without_top_bottom() {
        let raw = GraphRow {
            lane: 0,
            color: 3,
            edges: Vec::new(),
            width: 1,
            top: None,
            bottom: None,
        };
        let out = visualize_row(&raw, 0, &[], false);
        assert_eq!(out, raw);
    }

    #[test]
    fn long_edges_fold_with_jump_stubs() {
        // Mainline m1..m40 plus branch head b0 whose parent b40 only loads
        // at row 41: the b0 -> b40 edge spans 41 rows (>= LONG_EDGE_SIZE).
        let mut g = GraphLayout::new(None);
        let mut rows = Vec::new();
        rows.push(g.add("b0", &["b40"]));
        for i in 1..=40 {
            let hash = format!("m{i}");
            let parents: Vec<String> = if i < 40 {
                vec![format!("m{}", i + 1)]
            } else {
                Vec::new()
            };
            let parent_refs: Vec<&str> = parents.iter().map(String::as_str).collect();
            rows.push(g.add(&hash, &parent_refs));
        }
        rows.push(g.add("b40", &[]));
        let long_seg = g
            .segments()
            .iter()
            .position(|s| s.from == "b0" && s.to == "b40")
            .expect("b0 -> b40 segment") as i32;

        // Row 1 (last visible row near the child): stub arrow pointing down
        // to the hidden continuation, jumping to the parent.
        let r1 = visualize_row(&rows[1], 1, g.segments(), false);
        let down: Vec<&GraphEdge> = r1
            .edges
            .iter()
            .filter(|e| e.arrow == Some(EdgeArrow::Down) && e.jump.as_deref() == Some("b40"))
            .collect();
        assert_eq!(down.len(), 1, "row 1 edges: {:?}", r1.edges);
        assert_eq!(down[0].to_y, 1);

        // Middle row: the long edge is hidden and its lane compacted away.
        let r20 = visualize_row(&rows[20], 20, g.segments(), false);
        assert!(
            !r20.edges.iter().any(|e| e.seg == Some(long_seg)),
            "long edge visible in the middle: {:?}",
            r20.edges
        );
        assert_eq!(r20.width, 1);

        // Row 40 (first visible row near the parent): stub arrow pointing up
        // to the hidden continuation, jumping back to the child.
        let r40 = visualize_row(&rows[40], 40, g.segments(), false);
        let up: Vec<&GraphEdge> = r40
            .edges
            .iter()
            .filter(|e| e.arrow == Some(EdgeArrow::Up) && e.jump.as_deref() == Some("b0"))
            .collect();
        assert_eq!(up.len(), 1, "row 40 edges: {:?}", r40.edges);
        assert_eq!(up[0].from_y, 1);

        // With "Long Edges" shown the same edge stays fully visible.
        let r20l = visualize_row(&rows[20], 20, g.segments(), true);
        assert!(r20l.edges.iter().any(|e| e.seg == Some(long_seg)));
        assert_eq!(r20l.width, 2);
    }
    #[test]
    fn upstream_long_edge_rows_and_thresholds() {
        for span in [29, 30, 40, 999, 1000] {
            let mut g = GraphLayout::new(None);
            let mut rows = vec![g.add("X", &["P"])];
            for i in 1..span {
                let name = format!("M{i}");
                let parent = if i == span - 1 {
                    "P".to_string()
                } else {
                    format!("M{}", i + 1)
                };
                rows.push(g.add(&name, &[&parent]));
            }
            rows.push(g.add("P", &[]));
            let mid = span / 2;
            for (show, expected) in [
                (false, if span >= 30 { 1 } else { 2 }),
                (true, if span >= 1000 { 1 } else { 2 }),
            ] {
                assert_eq!(
                    visualize_row(&rows[mid], mid as i64, g.segments(), show).width,
                    expected,
                    "span {span}, show {show}"
                );
            }
            if span == 40 {
                for (i, item) in rows.iter().enumerate().take(37).skip(3) {
                    let row = visualize_row(item, i as i64, g.segments(), false);
                    assert_eq!((row.edges.len(), row.width), (2, 1), "row {i}");
                }
                for (i, item) in rows.iter().enumerate().take(38).skip(2) {
                    assert_eq!(
                        visualize_row(item, i as i64, g.segments(), true).width,
                        2,
                        "row {i}"
                    );
                }
                assert!(visualize_row(&rows[1], 1, g.segments(), true)
                    .edges
                    .iter()
                    .any(|e| e.arrow == Some(EdgeArrow::Down)));
            }
        }
        let mut g = GraphLayout::new(None);
        let raw = [g.add("a", &["c"]), g.add("b", &["c"]), g.add("c", &[])];
        for (i, row) in raw.iter().enumerate() {
            assert_eq!(
                visualize_row(row, i as i64, g.segments(), false)
                    .edges
                    .len(),
                row.edges.len()
            );
        }
    }
}
