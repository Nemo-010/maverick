//! Launcher query matching and ranking.
//!
//! A query may be typed in either script, with or without Serbian diacritics,
//! and small typos are accepted. Transliteration and folding happen on the
//! query, not by rewriting the application index, so a desktop file keeps its
//! real display name.
//!
//! Matching and ranking are the same calculation: [`score`] returns how well an
//! entry matches, and [`rank`] sorts the matches with the best one first. Exact
//! names beat prefixes, prefixes beat substring matches, and fuzzy matches come
//! last, so a typo cannot push a worse result above an exact one.

use strsim::levenshtein;

use crate::desktop::DesktopEntry;
use crate::translit;

/// Indices of the matching entries, best match first.
///
/// An empty query keeps the index order, which is how the launcher shows all
/// applications before the user starts typing.
///
/// The launcher prepares the index once and calls [`rank_prepared`]; this is
/// the convenience form for tests, which only look at a handful of entries.
#[cfg(test)]
pub fn rank(entries: &[DesktopEntry], query: &str) -> Vec<usize> {
    let prepared = prepare(entries);
    rank_prepared(&prepared, query)
}

/// The parts of an entry the ranking compares, lowercased and folded once.
///
/// Every field here depends only on the entry, so the launcher builds this when
/// it loads the index and each keystroke then ranks without allocating per
/// entry. The words are the fuzzy-matching candidates: a long display name
/// ("GNU Image Manipulation Program") would exceed the distance budget even
/// when one word inside it is a near-exact hit.
#[derive(Debug, Clone)]
pub struct Prepared {
    name: String,
    id: String,
    executable: String,
    name_folded: String,
    id_folded: String,
    executable_folded: String,
    words: Vec<String>,
}

/// Precompute the comparison fields for every entry.
pub fn prepare(entries: &[DesktopEntry]) -> Vec<Prepared> {
    entries.iter().map(Prepared::new).collect()
}

impl Prepared {
    fn new(entry: &DesktopEntry) -> Self {
        let name = entry.name.to_lowercase();
        let id = entry.id.to_lowercase();
        let executable = entry.executable.to_lowercase();
        let name_folded = translit::fold(&name);
        let id_folded = translit::fold(&id);
        let executable_folded = translit::fold(&executable);

        let mut words = Vec::new();
        for field in [
            name.as_str(),
            name_folded.as_str(),
            id.as_str(),
            executable.as_str(),
        ] {
            words.extend(
                field
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .map(str::to_string),
            );
        }

        Self {
            name,
            id,
            executable,
            name_folded,
            id_folded,
            executable_folded,
            words,
        }
    }
}

/// [`rank`] over an already prepared index.
pub fn rank_prepared(prepared: &[Prepared], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..prepared.len()).collect();
    }

    let mut ranked: Vec<(i64, &str, usize)> = prepared
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            score_prepared(entry, &query).map(|score| (score, entry.name.as_str(), index))
        })
        .collect();

    ranked.sort_by(|(score_a, name_a, index_a), (score_b, name_b, index_b)| {
        score_b
            .cmp(score_a)
            .then_with(|| name_a.cmp(name_b))
            .then_with(|| index_a.cmp(index_b))
    });

    ranked.into_iter().map(|(_, _, index)| index).collect()
}

/// How well `entry` matches `query`; `None` when it does not match at all.
///
/// Direct matches are scored above every fuzzy match, and within each kind the
/// exact name is best, followed by a name prefix, a word prefix, and a
/// substring. The id and executable are fallbacks, so they rank below the
/// displayed name.
#[cfg(test)]
pub fn score(entry: &DesktopEntry, query: &str) -> Option<i64> {
    score_prepared(&Prepared::new(entry), query)
}

/// [`score`] over an already prepared entry.
pub fn score_prepared(entry: &Prepared, query: &str) -> Option<i64> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(0);
    }

    let alternate = translit::transliterate(&query);
    let folded = translit::fold(&query);
    let needles = [query.as_str(), alternate.as_str(), folded.as_str()];

    let name = entry.name.as_str();
    let id = entry.id.as_str();
    let executable = entry.executable.as_str();
    let name_folded = entry.name_folded.as_str();
    let id_folded = entry.id_folded.as_str();
    let executable_folded = entry.executable_folded.as_str();

    let fields = [
        (name, 8_000),
        (name_folded, 8_000),
        (id, 6_000),
        (id_folded, 6_000),
        (executable, 5_000),
        (executable_folded, 5_000),
    ];

    let mut best = None;

    for &needle in &needles {
        if needle.is_empty() {
            continue;
        }
        for &(field, base) in &fields {
            if let Some(score) = direct_score(field, needle, base) {
                best = Some(best.map_or(score, |best: i64| best.max(score)));
            }
        }
    }

    // Fuzzy matching is only useful once the query is long enough to have a
    // shape of its own; short queries would otherwise pull in everything.
    let length = query.chars().count();
    if length < 4 {
        return best;
    }

    let max_distance = (length / 3).max(2) as i64;
    // The best score any fuzzy candidate can reach. A direct match at or above
    // it already decides the entry, so the edit distances are not computed at
    // all: the answer is the same, and this is what keeps a query like
    // "firefox" from running Levenshtein over every word of every entry.
    let fuzzy_ceiling = 3_000 + max_distance * 100;
    if best.is_some_and(|best| best >= fuzzy_ceiling) {
        return best;
    }

    let mut candidates: Vec<&str> = Vec::new();
    candidates.extend_from_slice(&[
        name,
        id,
        executable,
        name_folded,
        id_folded,
        executable_folded,
    ]);
    candidates.extend(entry.words.iter().map(String::as_str));

    for &needle in &needles {
        if needle.is_empty() {
            continue;
        }
        for &candidate in &candidates {
            if candidate.is_empty() {
                continue;
            }
            let distance = levenshtein(needle, candidate) as i64;
            if distance > max_distance {
                continue;
            }

            // Fuzzy matches must stay below every direct match. Among fuzzy
            // matches, a smaller edit distance and a candidate closer in length
            // to the query wins.
            let extra = (candidate.chars().count().saturating_sub(length) as i64).min(100);
            let score = 3_000 + (max_distance - distance) * 100 - extra;
            best = Some(best.map_or(score, |best: i64| best.max(score)));
        }
    }

    best
}

fn direct_score(field: &str, needle: &str, base: i64) -> Option<i64> {
    if field == needle {
        return Some(base + 400);
    }

    let length = needle.chars().count();
    let extra = (field.chars().count().saturating_sub(length) as i64).min(100);

    if field.starts_with(needle) {
        return Some(base + 300 - extra);
    }

    if field
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(needle))
    {
        return Some(base + 200 - extra);
    }

    if let Some(position) = field.find(needle) {
        let position = field[..position].chars().count() as i64;
        return Some(base + 100 - extra - (position / 4).min(100));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, id: &str, executable: &str) -> DesktopEntry {
        DesktopEntry {
            id: id.into(),
            name: name.into(),
            exec: executable.into(),
            executable: executable.into(),
            icon: String::new(),
            wm_class: None,
            actions: Vec::new(),
        }
    }

    fn matches(entry: &DesktopEntry, query: &str) -> bool {
        score(entry, query).is_some()
    }

    fn ranked_names(entries: &[DesktopEntry], query: &str) -> Vec<String> {
        rank(entries, query)
            .into_iter()
            .map(|index| entries[index].name.clone())
            .collect()
    }

    #[test]
    fn latin_query_matches_a_cyrillic_name_and_back() {
        let cyrillic = entry("Ватрослав", "vatroslav", "vatroslav");
        let latin = entry("Vatroslav", "vatroslav", "vatroslav");

        assert!(matches(&cyrillic, "vatroslav"));
        assert!(matches(&latin, "Ватрослав"));
        assert!(matches(&cyrillic, "VATROSLAV"));
    }

    #[test]
    fn diacritics_can_be_omitted() {
        let entry = entry("Čuk", "cuk", "cuk");
        assert!(matches(&entry, "cuk"));
        assert!(matches(&entry, "Čuk"));
    }

    #[test]
    fn a_small_typo_still_finds_the_entry() {
        let entry = entry("Firefox", "firefox", "firefox");
        assert!(matches(&entry, "fierfox"));
        assert!(!matches(&entry, "zzzzzz"));
    }

    #[test]
    fn short_queries_do_not_use_fuzzy_matching() {
        let entry = entry("Files", "files", "files");
        assert!(matches(&entry, "fi"));
        assert!(!matches(&entry, "xy"));
    }

    #[test]
    fn an_exact_name_ranks_before_a_prefix_and_a_substring() {
        let entries = [
            entry("Firefox ESR", "firefox-esr", "firefox-esr"),
            entry("Files", "files", "files"),
            entry("Firefox", "firefox", "firefox"),
        ];

        assert_eq!(
            ranked_names(&entries, "firefox"),
            ["Firefox", "Firefox ESR"]
        );
    }

    #[test]
    fn a_prefix_ranks_before_a_substring() {
        let entries = [
            entry("Visual Studio Code", "code", "code"),
            entry("Code", "code", "code"),
        ];

        assert_eq!(
            ranked_names(&entries, "code"),
            ["Code", "Visual Studio Code"]
        );
    }

    #[test]
    fn a_name_prefix_outranks_a_flatpak_id_substring() {
        let entries = [
            entry("Decoder", "com.belmoussaoui.Decoder", "flatpak"),
            entry("Mousai", "mousai-AM", "mousai"),
        ];

        // `Decoder` only matches because the author's name is part of the
        // Flatpak id; `Mousai` matches the displayed name at its start.
        assert_eq!(ranked_names(&entries, "mou"), ["Mousai", "Decoder"]);
    }

    #[test]
    fn a_closer_typo_ranks_before_a_longer_match() {
        let entries = [
            entry("Firefox ESR", "firefox-esr", "firefox-esr"),
            entry("Firefox", "firefox", "firefox"),
        ];

        assert_eq!(
            ranked_names(&entries, "fierfox"),
            ["Firefox", "Firefox ESR"]
        );
    }

    #[test]
    fn the_prepared_index_ranks_like_the_direct_form() {
        let entries = [
            entry("Firefox", "firefox", "firefox"),
            entry("Firefox ESR", "firefox-esr", "firefox-esr"),
            entry("Files", "files", "files"),
            entry("GNU Image Manipulation Program", "gimp", "gimp"),
        ];
        let prepared = prepare(&entries);
        for query in ["", "fi", "firefox", "fierfox", "gimp", "image", "zzz"] {
            assert_eq!(
                rank_prepared(&prepared, query),
                rank(&entries, query),
                "prepared ranking differs for {query:?}"
            );
        }
    }

    #[test]
    fn an_empty_query_keeps_the_index_order() {
        let entries = [entry("Zed", "zed", "zed"), entry("Alpha", "alpha", "alpha")];

        assert_eq!(ranked_names(&entries, ""), ["Zed", "Alpha"]);
    }
}
