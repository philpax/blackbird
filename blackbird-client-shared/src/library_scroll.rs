//! The library's scroll indicator labels: what each group's label is in the
//! current sort order ([`label`]), and where the labels go on an indicator
//! of a given height ([`compute_positions`]).

use blackbird_core::SortOrder;

/// The scroll indicator label of a group in `sort_order`: its artist's
/// initial for alphabetical sorting, its year for newest first, or the year
/// it was added (from `added`, a date in ISO 8601 form) for recently added.
/// A group without what the order needs is labelled "?"; most played has no
/// labels, so its labels are empty.
///
/// The label is uppercased, so frontends measure it as it is drawn (the
/// uppercase of an initial can be wider, e.g. "ß" becomes "SS").
pub fn label(
    sort_order: SortOrder,
    artist: &str,
    year: Option<i32>,
    added: Option<&str>,
) -> String {
    match sort_order {
        SortOrder::Alphabetical => artist
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .collect(),
        SortOrder::NewestFirst => year.map_or_else(|| "?".to_string(), |y| y.to_string()),
        SortOrder::RecentlyAdded => added
            .map(|added| added.chars().take(4).collect::<String>())
            .filter(|year| !year.is_empty())
            .unwrap_or_else(|| "?".to_string()),
        SortOrder::MostPlayed => String::new(),
    }
}

/// Computes the scroll indicator labels for an indicator `visible_height`
/// rows (or pixels) tall.
///
/// Takes an iterator of (label, line_count) pairs for each group, with the
/// labels from [`label`], and returns a list of (label, row) pairs, where
/// `row` is the indicator row at which the label's section starts. Labels
/// closer together than one row are merged, keeping the label with the most
/// entries. Entries with an empty label take up rows but get no label.
pub fn compute_positions<'a>(
    entries: impl Iterator<Item = (&'a str, usize)>,
    visible_height: usize,
) -> Vec<(String, usize)> {
    if visible_height == 0 {
        return Vec::new();
    }
    let mut label_positions: Vec<(String, f32, usize)> = Vec::new();
    let mut current_line = 0usize;
    let mut last_label: Option<&str> = None;

    let entries: Vec<_> = entries.collect();
    let total_lines: usize = entries.iter().map(|(_, lines)| lines).sum();

    if total_lines == 0 {
        return Vec::new();
    }

    for (label, line_count) in entries {
        if label.is_empty() {
            current_line += line_count;
            continue;
        }

        if last_label != Some(label) {
            let fraction = current_line as f32 / total_lines as f32;
            label_positions.push((label.to_string(), fraction, 1));
            last_label = Some(label);
        } else if let Some(last) = label_positions.last_mut() {
            last.2 += 1;
        }

        current_line += line_count;
    }

    if label_positions.is_empty() {
        return Vec::new();
    }

    let height = visible_height as f32;
    cluster_labels(label_positions, 1.0 / height)
        .into_iter()
        .map(|(label, fraction)| (label, (fraction * height) as usize))
        .collect()
}

/// Clusters labels that are too close together, keeping the one with highest count.
fn cluster_labels(positions: Vec<(String, f32, usize)>, threshold: f32) -> Vec<(String, f32)> {
    let mut clustered: Vec<(String, f32)> = Vec::new();
    let mut i = 0;

    while i < positions.len() {
        let mut cluster_end = i + 1;

        while cluster_end < positions.len() {
            let distance = positions[cluster_end].1 - positions[i].1;
            if distance >= threshold {
                break;
            }
            cluster_end += 1;
        }

        let best = positions[i..cluster_end]
            .iter()
            .max_by_key(|(_, _, count)| count)
            .unwrap();

        clustered.push((best.0.clone(), best.1));
        i = cluster_end;
    }

    clustered
}
