//! Natural-language search query parser (Russian and English).
//!
//! Extracts structured file-kind, extension, size-bound, and date-window filters
//! from free-form search text while preserving any unmatched tokens in
//! `residual_query`.

use std::collections::BTreeSet;

/// Coarse file kind recognized in natural-language search queries.
/// Mirrors `folderfox_engine::fs::Category` for the categories users name in search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NlqKind {
    Image,
    Video,
    Audio,
    Document,
    Archive,
    Code,
}

/// Inclusive byte-size bounds extracted from a natural-language query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SizeRange {
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
}

impl SizeRange {
    pub fn is_empty(&self) -> bool {
        self.min_bytes.is_none() && self.max_bytes.is_none()
    }
}

/// Modification-date window extracted from a natural-language query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateRange {
    #[default]
    Any,
    Today,
    Yesterday,
    Week,
    Month,
    Year,
}

/// Pure, UI-free filter specification parsed from a natural-language query.
///
/// `folderfox-core` cannot depend on `src/pane_helpers.rs::FilterSpec` or
/// `folderfox_engine::fs::Category`, so this captures the equivalent filter
/// predicates for lossless mapping at the application layer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterSpec {
    pub kinds: BTreeSet<NlqKind>,
    pub extensions: BTreeSet<String>,
    pub size: SizeRange,
    pub date: DateRange,
}

impl FilterSpec {
    pub fn is_active(&self) -> bool {
        !self.kinds.is_empty()
            || !self.extensions.is_empty()
            || !self.size.is_empty()
            || self.date != DateRange::Any
    }
}

/// Parsed natural-language query result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NlqParsed {
    pub spec: FilterSpec,
    pub residual_query: String,
    pub matched: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeCmp {
    Min,
    Max,
}

const KB: u64 = 1024;
const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * 1024 * 1024;

/// Parses Russian and English natural-language filter phrases from `input`.
pub fn parse_nlq(input: &str) -> NlqParsed {
    let raw_tokens: Vec<&str> = input.split_whitespace().collect();
    if raw_tokens.is_empty() {
        return NlqParsed::default();
    }
    let norm_tokens: Vec<String> = raw_tokens.iter().map(|t| normalize_token(t)).collect();
    let norm_refs: Vec<&str> = norm_tokens.iter().map(String::as_str).collect();

    let mut spec = FilterSpec::default();
    let mut residual: Vec<&str> = Vec::with_capacity(raw_tokens.len());
    let mut matched = false;

    let mut i = 0;
    while i < raw_tokens.len() {
        if let Some((consumed, date)) = match_date(&norm_refs, i) {
            spec.date = date;
            matched = true;
            i += consumed;
            continue;
        }
        if let Some((consumed, cmp, bytes)) = match_size(&norm_refs, i) {
            match cmp {
                SizeCmp::Min => spec.size.min_bytes = Some(bytes),
                SizeCmp::Max => spec.size.max_bytes = Some(bytes),
            }
            matched = true;
            i += consumed;
            continue;
        }
        if let Some(tok) = norm_refs.get(i)
            && apply_kind(tok, &mut spec)
        {
            matched = true;
            i += 1;
            continue;
        }
        if let Some(raw) = raw_tokens.get(i) {
            residual.push(raw);
        }
        i += 1;
    }

    NlqParsed {
        spec,
        residual_query: residual.join(" "),
        matched,
    }
}

fn normalize_token(raw: &str) -> String {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | '(' | ')' | '[' | ']' | '"' | '\'' | '«' | '»'
        )
    })
    .to_lowercase()
}

fn match_date(tokens: &[&str], idx: usize) -> Option<(usize, DateRange)> {
    let slice3 = tokens.get(idx..idx + 3);
    if let Some([a, b, c]) = slice3 {
        let range = match (*a, *b, *c) {
            ("на", "этой", "неделе")
            | ("за", "эту", "неделю")
            | ("на", "прошлой", "неделе")
            | ("за", "прошлую", "неделю") => Some(DateRange::Week),
            ("в", "этом", "месяце")
            | ("за", "этот", "месяц")
            | ("в", "прошлом", "месяце")
            | ("за", "прошлый", "месяц") => Some(DateRange::Month),
            ("в", "этом", "году")
            | ("за", "этот", "год")
            | ("в", "прошлом", "году")
            | ("за", "прошлый", "год") => Some(DateRange::Year),
            _ => None,
        };
        if let Some(r) = range {
            return Some((3, r));
        }
    }

    let slice2 = tokens.get(idx..idx + 2);
    if let Some([a, b]) = slice2 {
        let range = match (*a, *b) {
            ("this", "week")
            | ("last", "week")
            | ("за", "неделю")
            | ("прошлая", "неделя")
            | ("прошлую", "неделю") => Some(DateRange::Week),
            ("this", "month")
            | ("last", "month")
            | ("за", "месяц")
            | ("прошлый", "месяц")
            | ("прошлого", "месяца") => Some(DateRange::Month),
            ("this", "year")
            | ("last", "year")
            | ("за", "год")
            | ("прошлый", "год")
            | ("прошлого", "года") => Some(DateRange::Year),
            _ => None,
        };
        if let Some(r) = range {
            return Some((2, r));
        }
    }

    let tok = *tokens.get(idx)?;
    match tok {
        "today" | "сегодня" => Some((1, DateRange::Today)),
        "yesterday" | "вчера" => Some((1, DateRange::Yesterday)),
        _ => None,
    }
}

fn match_size(tokens: &[&str], idx: usize) -> Option<(usize, SizeCmp, u64)> {
    let first = *tokens.get(idx)?;

    // Single-token form: ">5mb", ">=10kb", "<100кб", "≤2гб".
    if let Some((cmp, rest)) = strip_symbol_cmp(first)
        && !rest.is_empty()
    {
        if let Some(bytes) = parse_size_combined(rest) {
            return Some((1, cmp, bytes));
        }
        if let Some(unit) = tokens.get(idx + 1)
            && let Some(bytes) = parse_size_parts(rest, unit)
        {
            return Some((2, cmp, bytes));
        }
    }

    // Two-word comparator phrases: "larger than 10mb", "не меньше 5 мб".
    if let Some([a, b]) = tokens.get(idx..idx + 2) {
        let cmp = match (*a, *b) {
            ("larger", "than")
            | ("bigger", "than")
            | ("greater", "than")
            | ("more", "than")
            | ("at", "least")
            | ("не", "меньше")
            | ("не", "менее") => Some(SizeCmp::Min),
            ("smaller", "than")
            | ("less", "than")
            | ("at", "most")
            | ("up", "to")
            | ("не", "больше")
            | ("не", "более") => Some(SizeCmp::Max),
            _ => None,
        };
        if let Some(cmp) = cmp
            && let Some((value_consumed, bytes)) = parse_size_at(tokens, idx + 2)
        {
            return Some((2 + value_consumed, cmp, bytes));
        }
    }

    // Single-word comparator: "> 5 mb", "over 5 mb", "больше 5 мб", "от 10 мб", "до 2 гб".
    let cmp = match first {
        ">" | ">=" | "≥" | "over" | "above" | "больше" | "более" | "свыше" | "от" => {
            Some(SizeCmp::Min)
        }
        "<" | "<=" | "≤" | "under" | "below" | "меньше" | "менее" | "до" => Some(SizeCmp::Max),
        _ => None,
    }?;
    let (value_consumed, bytes) = parse_size_at(tokens, idx + 1)?;
    Some((1 + value_consumed, cmp, bytes))
}

fn strip_symbol_cmp(token: &str) -> Option<(SizeCmp, &str)> {
    if let Some(rest) = token.strip_prefix(">=") {
        return Some((SizeCmp::Min, rest));
    }
    if let Some(rest) = token.strip_prefix("<=") {
        return Some((SizeCmp::Max, rest));
    }
    if let Some(rest) = token.strip_prefix('>') {
        return Some((SizeCmp::Min, rest));
    }
    if let Some(rest) = token.strip_prefix('≥') {
        return Some((SizeCmp::Min, rest));
    }
    if let Some(rest) = token.strip_prefix('<') {
        return Some((SizeCmp::Max, rest));
    }
    if let Some(rest) = token.strip_prefix('≤') {
        return Some((SizeCmp::Max, rest));
    }
    None
}

fn parse_size_at(tokens: &[&str], idx: usize) -> Option<(usize, u64)> {
    let first = *tokens.get(idx)?;
    if let Some(bytes) = parse_size_combined(first) {
        return Some((1, bytes));
    }
    let unit = *tokens.get(idx + 1)?;
    let bytes = parse_size_parts(first, unit)?;
    Some((2, bytes))
}

fn parse_size_combined(token: &str) -> Option<u64> {
    let mut num_buf = String::new();
    let mut unit_buf = String::new();
    let mut in_unit = false;
    for ch in token.chars() {
        if !in_unit && (ch.is_ascii_digit() || ch == '.' || ch == ',') {
            num_buf.push(ch);
        } else {
            in_unit = true;
            unit_buf.push(ch);
        }
    }
    if num_buf.is_empty() || unit_buf.is_empty() {
        return None;
    }
    parse_size_parts(&num_buf, &unit_buf)
}

fn parse_size_parts(num_str: &str, unit_str: &str) -> Option<u64> {
    let multiplier = parse_unit_multiplier(unit_str)?;
    if num_str.is_empty() {
        return None;
    }
    let normalized_num = num_str.replace(',', ".");
    if let Ok(int_val) = normalized_num.parse::<u64>() {
        return int_val.checked_mul(multiplier);
    }
    let float_val = normalized_num.parse::<f64>().ok()?;
    if !float_val.is_finite() || float_val < 0.0 {
        return None;
    }
    let bytes = (float_val * multiplier as f64).round();
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

fn parse_unit_multiplier(unit: &str) -> Option<u64> {
    match unit {
        "b" | "byte" | "bytes" | "б" | "байт" | "байта" | "байтов" => Some(1),
        "kb" | "k" | "kib" | "кб" | "к" | "киб" => Some(KB),
        "mb" | "m" | "mib" | "мб" | "м" | "миб" => Some(MB),
        "gb" | "g" | "gib" | "гб" | "г" | "гиб" => Some(GB),
        _ => None,
    }
}

fn apply_kind(token: &str, spec: &mut FilterSpec) -> bool {
    match token {
        "pdf" | "pdfs" | "пдф" => {
            spec.kinds.insert(NlqKind::Document);
            spec.extensions.insert("pdf".to_string());
            true
        }
        "images" | "image" | "img" | "photos" | "photo" | "pictures" | "picture" | "pic"
        | "pics" | "фото" | "фотки" | "картинки" | "картинка" | "изображения" | "изображение"
        | "снимки" => {
            spec.kinds.insert(NlqKind::Image);
            true
        }
        "видео" | "видосы" | "ролики" | "videos" | "video" | "movies" | "movie" => {
            spec.kinds.insert(NlqKind::Video);
            true
        }
        "аудио" | "музыка" | "песни" | "audio" | "music" | "songs" => {
            spec.kinds.insert(NlqKind::Audio);
            true
        }
        "mp3" => {
            spec.kinds.insert(NlqKind::Audio);
            spec.extensions.insert("mp3".to_string());
            true
        }
        "архивы" | "архив" | "archives" | "archive" => {
            spec.kinds.insert(NlqKind::Archive);
            true
        }
        "zip" => {
            spec.kinds.insert(NlqKind::Archive);
            spec.extensions.insert("zip".to_string());
            true
        }
        "документы" | "документ" | "доки" | "docs" | "doc" | "documents" | "document" => {
            spec.kinds.insert(NlqKind::Document);
            true
        }
        "таблицы" | "таблица" | "spreadsheets" | "spreadsheet" | "excel" => {
            spec.kinds.insert(NlqKind::Document);
            for ext in ["xlsx", "xls", "ods", "csv"] {
                spec.extensions.insert(ext.to_string());
            }
            true
        }
        "xlsx" => {
            spec.kinds.insert(NlqKind::Document);
            spec.extensions.insert("xlsx".to_string());
            true
        }
        "код" | "исходники" | "code" | "source" | "sources" => {
            spec.kinds.insert(NlqKind::Code);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mixed_ru_en_query() {
        let parsed = parse_nlq("pdf report за прошлый месяц > 5 мб");
        assert!(parsed.matched);
        assert!(parsed.spec.is_active());
        assert_eq!(parsed.residual_query, "report");
        assert!(parsed.spec.kinds.contains(&NlqKind::Document));
        assert!(parsed.spec.extensions.contains("pdf"));
        assert_eq!(parsed.spec.date, DateRange::Month);
        assert_eq!(
            parsed.spec.size,
            SizeRange {
                min_bytes: Some(5 * MB),
                max_bytes: None,
            }
        );
    }

    #[test]
    fn parses_english_kinds_dates_and_sizes() {
        let p = parse_nlq("photos today over 5 mb");
        assert!(p.matched);
        assert!(p.spec.kinds.contains(&NlqKind::Image));
        assert_eq!(p.spec.date, DateRange::Today);
        assert_eq!(p.spec.size.min_bytes, Some(5 * MB));
        assert_eq!(p.residual_query, "");

        let p2 = parse_nlq("videos this week larger than 10mb");
        assert!(p2.matched);
        assert!(p2.spec.kinds.contains(&NlqKind::Video));
        assert_eq!(p2.spec.date, DateRange::Week);
        assert_eq!(p2.spec.size.min_bytes, Some(10 * MB));

        let p3 = parse_nlq("archives last month under 100kb");
        assert!(p3.matched);
        assert!(p3.spec.kinds.contains(&NlqKind::Archive));
        assert_eq!(p3.spec.date, DateRange::Month);
        assert_eq!(p3.spec.size.max_bytes, Some(100 * KB));

        let p4 = parse_nlq("spreadsheets this year smaller than 1 gb");
        assert!(p4.matched);
        assert!(p4.spec.kinds.contains(&NlqKind::Document));
        assert!(p4.spec.extensions.contains("xlsx"));
        assert!(p4.spec.extensions.contains("csv"));
        assert_eq!(p4.spec.date, DateRange::Year);
        assert_eq!(p4.spec.size.max_bytes, Some(GB));

        let p5 = parse_nlq("code yesterday < 100 kb");
        assert!(p5.matched);
        assert!(p5.spec.kinds.contains(&NlqKind::Code));
        assert_eq!(p5.spec.date, DateRange::Yesterday);
        assert_eq!(p5.spec.size.max_bytes, Some(100 * KB));
    }

    #[test]
    fn parses_russian_kinds_dates_and_sizes() {
        let p = parse_nlq("фото вчера больше 5 мб");
        assert!(p.matched);
        assert!(p.spec.kinds.contains(&NlqKind::Image));
        assert_eq!(p.spec.date, DateRange::Yesterday);
        assert_eq!(p.spec.size.min_bytes, Some(5 * MB));

        let p2 = parse_nlq("картинки на этой неделе от 10 мб");
        assert!(p2.matched);
        assert!(p2.spec.kinds.contains(&NlqKind::Image));
        assert_eq!(p2.spec.date, DateRange::Week);
        assert_eq!(p2.spec.size.min_bytes, Some(10 * MB));

        let p3 = parse_nlq("видео прошлая неделя до 2 гб");
        assert!(p3.matched);
        assert!(p3.spec.kinds.contains(&NlqKind::Video));
        assert_eq!(p3.spec.date, DateRange::Week);
        assert_eq!(p3.spec.size.max_bytes, Some(2 * GB));

        let p4 = parse_nlq("аудио музыка в этом месяце меньше 500 кб");
        assert!(p4.matched);
        assert!(p4.spec.kinds.contains(&NlqKind::Audio));
        assert_eq!(p4.spec.date, DateRange::Month);
        assert_eq!(p4.spec.size.max_bytes, Some(500 * KB));

        let p5 = parse_nlq("пдф документы в этом году");
        assert!(p5.matched);
        assert!(p5.spec.kinds.contains(&NlqKind::Document));
        assert!(p5.spec.extensions.contains("pdf"));
        assert_eq!(p5.spec.date, DateRange::Year);

        let p6 = parse_nlq("таблицы за неделю бюджет");
        assert!(p6.matched);
        assert!(p6.spec.kinds.contains(&NlqKind::Document));
        assert!(p6.spec.extensions.contains("ods"));
        assert_eq!(p6.spec.date, DateRange::Week);
        assert_eq!(p6.residual_query, "бюджет");

        let p7 = parse_nlq("код за месяц parser");
        assert!(p7.matched);
        assert!(p7.spec.kinds.contains(&NlqKind::Code));
        assert_eq!(p7.spec.date, DateRange::Month);
        assert_eq!(p7.residual_query, "parser");
    }

    #[test]
    fn plain_queries_do_not_match() {
        for q in [
            "",
            "   ",
            "annual report 2026",
            "отчет за квартал",
            "письмо от мамы",
            "дорога до дома",
            "over the rainbow",
            "under construction",
        ] {
            let parsed = parse_nlq(q);
            assert!(!parsed.matched, "expected no match for {q:?}");
            assert!(!parsed.spec.is_active(), "expected inactive spec for {q:?}");
            assert_eq!(
                parsed.residual_query,
                q.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
    }

    #[test]
    fn handles_compact_decimal_bounds_and_punctuation() {
        let p = parse_nlq("pdfs, >1.5mb <10,5mb budget");
        assert!(p.matched);
        assert!(p.spec.extensions.contains("pdf"));
        assert_eq!(
            p.spec.size.min_bytes,
            Some((1.5 * MB as f64).round() as u64)
        );
        assert_eq!(
            p.spec.size.max_bytes,
            Some((10.5 * MB as f64).round() as u64)
        );
        assert_eq!(p.residual_query, "budget");

        let p_bytes = parse_nlq("docs >= 512 b <= 4096 б");
        assert!(p_bytes.matched);
        assert_eq!(p_bytes.spec.size.min_bytes, Some(512));
        assert_eq!(p_bytes.spec.size.max_bytes, Some(4096));

        let p_overflow = parse_nlq("> 999999999999999 gb");
        assert!(!p_overflow.matched);
        assert_eq!(p_overflow.residual_query, "> 999999999999999 gb");
    }
}
