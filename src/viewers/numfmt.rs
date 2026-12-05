//! Spreadsheet number formats (`0.00`, `#,##0 "₽"`, `0%`, `dd.mm.yyyy`,
//! `[h]:mm`...) applied to a cell's number, the way a spreadsheet shows it.
//! Covers sections, literals, colours and locale tags, thousands, scaling,
//! percent, scientific notation, dates, times and elapsed time; fractions
//! fall back to the general format.

/// Separators and month/day names of the language the value is shown in.
#[derive(Clone, Copy)]
pub struct Locale {
    pub decimal: char,
    pub thousands: char,
    pub ru: bool,
}

impl Locale {
    #[cfg_attr(not(test), allow(dead_code))]
    pub const EN: Locale = Locale { decimal: '.', thousands: ',', ru: false };
    pub const RU: Locale = Locale { decimal: ',', thousands: '\u{a0}', ru: true };
}

const MONTHS_EN: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const MONTHS_RU: [&str; 12] =
    ["Январь", "Февраль", "Март", "Апрель", "Май", "Июнь", "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь", "Декабрь"];
/// Months with a day ("5 января"), as Russian Excel shows `d mmmm`.
const MONTHS_RU_GEN: [&str; 12] =
    ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
const MONTHS_RU_SHORT: [&str; 12] = ["янв", "фев", "мар", "апр", "май", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];
const DAYS_EN: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const DAYS_RU: [&str; 7] = ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"];
const DAYS_RU_SHORT: [&str; 7] = ["Вс", "Пн", "Вт", "Ср", "Чт", "Пт", "Сб"];

/// The format code of a built-in format id as the locale shows it: the
/// US short date of the table reads as the local one.
pub fn builtin(id: u32, loc: Locale) -> Option<&'static str> {
    if loc.ru {
        match id {
            14 => return Some("dd.mm.yyyy"),
            15 => return Some("dd.mmm.yy"),
            22 => return Some("dd.mm.yyyy h:mm"),
            _ => {}
        }
    }
    craft_xlsx::builtin_format(id)
}

/// Whether the code shows dates or times (the cell is then not a plain number).
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_date(code: &str) -> bool {
    let section = split_sections(code).into_iter().next().unwrap_or_default();
    parse(&section).date
}

/// Longest format code read; Excel allows 255 characters. Longer codes
/// (only a hostile file has them) are shown as General.
const MAX_CODE: usize = 255;

/// `[>100]`, `[<=0]`... at the start of a section: (operator, number).
fn condition(section: &str) -> Option<(&'static str, f64)> {
    let mut rest = section;
    while let Some(open) = rest.find('[') {
        let close = open + rest[open..].find(']')?;
        let inner = rest[open + 1..close].trim();
        for op in ["<=", ">=", "<>", "<", ">", "="] {
            if let Some(n) = inner.strip_prefix(op) {
                return n.trim().parse().ok().map(|n| (op, n));
            }
        }
        rest = &rest[close + 1..];
    }
    None
}

fn holds(op: &str, v: f64, n: f64) -> bool {
    match op {
        "<=" => v <= n,
        ">=" => v >= n,
        "<>" => v != n,
        "<" => v < n,
        ">" => v > n,
        _ => v == n,
    }
}

/// `value` formatted by `code`.
pub fn format(value: f64, code: &str, date_1904: bool, loc: Locale) -> String {
    if !value.is_finite() {
        return "#NUM!".into();
    }
    if code.chars().count() > MAX_CODE {
        return general(value, loc);
    }
    let sections = split_sections(code);
    if sections.len() == 1 && (sections[0].trim().is_empty() || sections[0].trim().eq_ignore_ascii_case("general")) {
        return general(value, loc);
    }
    let conditions: Vec<_> = sections.iter().map(|s| condition(s)).collect();
    // (section, number shown without its sign, the sign to put back)
    let (section, v, sign) = if conditions.iter().any(Option::is_some) {
        // Own conditions: the first section that holds; the number keeps its sign.
        let pick = sections
            .iter()
            .zip(&conditions)
            .take(3)
            .find(|(_, c)| c.is_none_or(|(op, n)| holds(op, value, n)));
        match pick {
            Some((s, _)) => (s, value.abs(), if value < 0.0 { "-" } else { "" }),
            None => return "#".repeat(8),
        }
    } else {
        match sections.len() {
            // One section for all: a negative number keeps its sign.
            1 => (&sections[0], value.abs(), if value < 0.0 { "-" } else { "" }),
            2 if value >= 0.0 => (&sections[0], value, ""),
            2 => (&sections[1], -value, ""),
            _ if value > 0.0 => (&sections[0], value, ""),
            _ if value < 0.0 => (&sections[1], -value, ""),
            _ => (&sections[2], value, ""),
        }
    };
    let f = parse(section);
    if f.date {
        return format_date(value, &f.tokens, date_1904, loc);
    }
    if f.general {
        return f.wrap(&format!("{sign}{}", general(v.abs(), loc)));
    }
    if f.placeholders.is_none() {
        // Only literals (`"-"` for zero): the text alone.
        return f.wrap("");
    }
    let body = format_number(v, &f, loc);
    // No minus before a number that rounds to zero.
    let zero = body.chars().all(|c| c == '0' || !c.is_ascii_digit());
    f.wrap(&if zero { body } else { format!("{sign}{body}") })
}

/// Excel's "General": integers as they are, other numbers with up to ten
/// significant digits, very large or small ones in scientific notation.
pub fn general(v: f64, loc: Locale) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    let text = if !(1e-9..1e11).contains(&a) {
        sci(v, 5, 2, true)
    } else if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        let int_digits = (a.log10().floor() as i32 + 1).max(1);
        let decimals = (10 - int_digits).max(0) as usize;
        trim_zeros(&fixed(v, decimals), 0)
    };
    text.replace('.', &loc.decimal.to_string())
}

/// `v` with `decimals` places, rounded half away from zero on its 15
/// significant digits as spreadsheets round (2.5 → 3, 0.125 → 0.13), not
/// on the exact binary value.
fn fixed(v: f64, decimals: usize) -> String {
    let sign = if v < 0.0 { "-" } else { "" };
    let zero = || if decimals == 0 { "0".to_string() } else { format!("0.{}", "0".repeat(decimals)) };
    if v == 0.0 || !v.is_finite() {
        return zero();
    }
    // 15 significant digits: d.dddddddddddddd e exp
    let s = format!("{:.14e}", v.abs());
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i64 = e.parse().unwrap_or(0);
    let digits: Vec<u8> = m.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    let mut int_len = exp + 1;
    let keep = int_len + decimals as i64;
    if keep < 0 {
        return zero();
    }
    let keep = keep as usize;
    let mut kept: Vec<u8> = (0..keep).map(|k| digits.get(k).copied().unwrap_or(0)).collect();
    if digits.get(keep).is_some_and(|&d| d >= 5) {
        let mut k = kept.len();
        loop {
            if k == 0 {
                kept.insert(0, 1);
                int_len += 1;
                break;
            }
            k -= 1;
            if kept[k] == 9 {
                kept[k] = 0;
            } else {
                kept[k] += 1;
                break;
            }
        }
    }
    let text = |d: &[u8]| d.iter().map(|&x| char::from(b'0' + x)).collect::<String>();
    let (int, frac) = if int_len <= 0 {
        let lead = "0".repeat((-int_len) as usize);
        ("0".to_string(), format!("{lead}{}", text(&kept)))
    } else {
        let at = (int_len as usize).min(kept.len());
        (text(&kept[..at]), text(&kept[at..]))
    };
    let frac: String = frac.chars().take(decimals).collect();
    if decimals == 0 { format!("{sign}{int}") } else { format!("{sign}{int}.{frac}") }
}

/// `1.23E+04` from mantissa decimals and exponent digits.
fn sci(v: f64, decimals: usize, exp_digits: usize, trim: bool) -> String {
    let s = format!("{v:.decimals$E}");
    let (m, e) = s.split_once('E').unwrap_or((&s, "0"));
    let m = if trim { trim_zeros(m, 0) } else { m.to_string() };
    let n: i32 = e.parse().unwrap_or(0);
    let sign = if n < 0 { '-' } else { '+' };
    format!("{m}E{sign}{:0exp_digits$}", n.abs())
}

/// Drops trailing zeros of the fraction, keeping at least `keep` of them.
fn trim_zeros(s: &str, keep: usize) -> String {
    let Some(dot) = s.find('.') else { return s.to_string() };
    let mut end = s.len();
    while end > dot + 1 + keep && s.as_bytes()[end - 1] == b'0' {
        end -= 1;
    }
    if end == dot + 1 {
        end = dot;
    }
    s[..end].to_string()
}

/// Splits at `;` outside quotes, escapes and brackets.
fn split_sections(code: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = code.chars();
    let (mut quote, mut bracket) = (false, false);
    while let Some(c) = chars.next() {
        let cur = out.last_mut().expect("never empty");
        match c {
            '"' if !bracket => {
                quote = !quote;
                cur.push(c);
            }
            '\\' if !quote => {
                cur.push(c);
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '[' if !quote => {
                bracket = true;
                cur.push(c);
            }
            ']' if !quote => {
                bracket = false;
                cur.push(c);
            }
            ';' if !quote && !bracket => out.push(String::new()),
            _ => cur.push(c),
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Lit(String),
    /// Where the number goes.
    Num,
    Year(usize),
    Month(usize),
    Minute(usize),
    Day(usize),
    Hour(usize),
    Second(usize),
    /// `.0`, `.00` after seconds.
    Frac(usize),
    AmPm(bool),
    Elapsed(char, usize),
}

#[derive(Default)]
struct Fmt {
    tokens: Vec<Tok>,
    date: bool,
    general: bool,
    /// The number part as written (`#,##0.00`, `0.0E+00`).
    placeholders: Option<String>,
    /// Trailing commas after the last placeholder: divide by 1000 each.
    scale: i32,
    percent: i32,
}

impl Fmt {
    /// The literals around the number.
    fn wrap(&self, number: &str) -> String {
        let mut out = String::new();
        let mut placed = false;
        for t in &self.tokens {
            match t {
                Tok::Lit(s) => out.push_str(s),
                Tok::Num if !placed => {
                    out.push_str(number);
                    placed = true;
                }
                _ => {}
            }
        }
        if !placed {
            out.push_str(number);
        }
        out.trim().to_string()
    }
}

fn push_lit(f: &mut Fmt, s: &str) {
    match f.tokens.last_mut() {
        Some(Tok::Lit(l)) => l.push_str(s),
        _ => f.tokens.push(Tok::Lit(s.to_string())),
    }
}

fn parse(section: &str) -> Fmt {
    let mut f = Fmt::default();
    let chars: Vec<char> = section.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let starts = |i: usize, word: &str| word.chars().enumerate().all(|(k, w)| lower.get(i + k) == Some(&w));
    let run = |i: usize, c: char| lower[i..].iter().take_while(|&&x| x == c).count();
    let mut num = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                let end = chars[i + 1..].iter().position(|&x| x == '"').map_or(chars.len(), |p| i + 1 + p);
                let s: String = chars[i + 1..end].iter().collect();
                push_lit(&mut f, &s);
                i = end + 1;
                continue;
            }
            '\\' => {
                if let Some(n) = chars.get(i + 1) {
                    push_lit(&mut f, &n.to_string());
                }
                i += 2;
                continue;
            }
            '_' => {
                push_lit(&mut f, " ");
                i += 2;
                continue;
            }
            '*' => {
                i += 2;
                continue;
            }
            '[' => {
                let end = chars[i..].iter().position(|&x| x == ']').map_or(chars.len(), |p| i + p);
                let inner: String = chars[i + 1..end].iter().collect();
                let low = inner.to_ascii_lowercase();
                let all = |ch: char| !low.is_empty() && low.chars().all(|x| x == ch);
                if let Some(cur) = inner.strip_prefix('$') {
                    // `[$₽-419]`: the currency symbol; `[$-419]`: the locale only.
                    push_lit(&mut f, cur.split('-').next().unwrap_or(""));
                } else if let Some(ch) = ['h', 'm', 's'].into_iter().find(|&ch| all(ch)) {
                    f.date = true;
                    f.tokens.push(Tok::Elapsed(ch, low.len()));
                }
                // Colours and conditions show nothing.
                i = end + 1;
                continue;
            }
            _ => {}
        }
        if starts(i, "general") {
            f.general = true;
            f.tokens.push(Tok::Num);
            i += 7;
            continue;
        }
        if starts(i, "am/pm") || starts(i, "a/p") {
            let full = starts(i, "am/pm");
            f.date = true;
            f.tokens.push(Tok::AmPm(full));
            i += if full { 5 } else { 3 };
            continue;
        }
        let l = lower[i];
        if matches!(l, 'y' | 'e' | 'm' | 'd' | 'h' | 's') {
            let n = run(i, l);
            f.date = true;
            f.tokens.push(match l {
                'y' => Tok::Year(n),
                'e' => Tok::Year(4),
                'm' => Tok::Month(n),
                'd' => Tok::Day(n),
                'h' => Tok::Hour(n),
                _ => Tok::Second(n),
            });
            i += n;
            continue;
        }
        if c == '.' && f.date && chars.get(i + 1) == Some(&'0') {
            // `ss.00`: fractions of a second.
            let n = run(i + 1, '0');
            f.tokens.push(Tok::Frac(n));
            i += 1 + n;
            continue;
        }
        if c == '@' {
            // The text slot: a number there shows as General.
            f.general = true;
            f.tokens.push(Tok::Num);
            i += 1;
            continue;
        }
        if c == '%' {
            f.percent += 1;
            push_lit(&mut f, "%");
            i += 1;
            continue;
        }
        let digit = |k: usize| chars.get(k).is_some_and(|n| matches!(n, '0' | '#' | '?'));
        let opens = digit(i) || (c == '.' && digit(i + 1));
        if !opens || !num.is_empty() {
            // A comma, point or anything else outside the number is text.
            push_lit(&mut f, &c.to_string());
            i += 1;
            continue;
        }
        f.tokens.push(Tok::Num);
        while i < chars.len() {
            let d = chars[i];
            if matches!(d, '0' | '#' | '?' | '.' | ',') {
                num.push(d);
                i += 1;
            } else if (d == 'E' || d == 'e') && matches!(chars.get(i + 1), Some('+' | '-')) {
                num.push('E');
                num.push(chars[i + 1]);
                i += 2;
            } else if d == ' ' && digit(i + 1) && !num.contains('.') {
                // `# ##0`: a space as the thousands separator.
                num.push(',');
                i += 1;
            } else {
                break;
            }
        }
    }
    if f.date {
        // `m` right after an hour or right before seconds is minutes.
        let marks: Vec<usize> = (0..f.tokens.len()).filter(|&k| !matches!(f.tokens[k], Tok::Lit(_))).collect();
        for (p, &k) in marks.iter().enumerate() {
            if let Tok::Month(n) = f.tokens[k] {
                let prev = p.checked_sub(1).map(|q| &f.tokens[marks[q]]);
                let next = marks.get(p + 1).map(|&q| &f.tokens[q]);
                let after_hour = matches!(prev, Some(Tok::Hour(_) | Tok::Elapsed('h', _)));
                let before_sec = matches!(next, Some(Tok::Second(_) | Tok::Elapsed('s', _)));
                if (after_hour || before_sec) && n <= 2 {
                    f.tokens[k] = Tok::Minute(n);
                }
            }
        }
        f.tokens.retain(|t| *t != Tok::Num);
        return f;
    }
    if !num.is_empty() {
        let trimmed = num.trim_end_matches(',');
        f.scale = (num.len() - trimmed.len()) as i32;
        f.placeholders = Some(trimmed.to_string());
    }
    f
}

fn format_number(v: f64, f: &Fmt, loc: Locale) -> String {
    let pat = f.placeholders.as_deref().unwrap_or("0");
    let v = (v * 100f64.powi(f.percent) / 1000f64.powi(f.scale)).abs();
    if let Some((mant, exp)) = pat.split_once('E') {
        let (_, dec) = mant.split_once('.').unwrap_or((mant, ""));
        let digits = exp.trim_start_matches(['+', '-']).len().max(1);
        let s = sci(v, dec.len(), digits, false);
        let s = if exp.starts_with('-') { s.replace("E+", "E") } else { s };
        return s.replace('.', &loc.decimal.to_string());
    }
    let (int_pat, dec_pat) = pat.split_once('.').unwrap_or((pat, ""));
    let dec_pat: String = dec_pat.chars().filter(|c| matches!(c, '0' | '#' | '?')).collect();
    let decimals = dec_pat.len();
    let min_dec = dec_pat.trim_end_matches(['#', '?']).len();
    let min_int = int_pat.chars().filter(|&c| c == '0').count();
    let thousands = int_pat.contains(',');
    let s = trim_zeros(&fixed(v, decimals), min_dec);
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let int = int.trim_start_matches('0');
    let mut int = format!("{}{int}", "0".repeat(min_int.saturating_sub(int.len())));
    if thousands && int.len() > 3 {
        let mut grouped = String::new();
        for (k, ch) in int.chars().enumerate() {
            if k > 0 && (int.len() - k) % 3 == 0 {
                grouped.push(loc.thousands);
            }
            grouped.push(ch);
        }
        int = grouped;
    }
    let mut out = int;
    if !frac.is_empty() {
        out.push(loc.decimal);
        out.push_str(frac);
    } else if out.is_empty() && !pat.starts_with('.') {
        out.push('0');
    }
    out
}

/// Days since 1970-01-01 → (year, month, day).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn format_date(v: f64, tokens: &[Tok], date_1904: bool, loc: Locale) -> String {
    if !(0.0..2_958_466.0).contains(&v) {
        return "#".repeat(8);
    }
    let frac_digits = tokens.iter().find_map(|t| if let Tok::Frac(n) = t { Some(*n) } else { None }).unwrap_or(0).min(3);
    let unit = 10i64.pow(frac_digits as u32);
    // Time in 1/unit seconds, rounded as shown.
    let total = (v * 86_400.0 * unit as f64).round() as i64;
    let days = total.div_euclid(86_400 * unit);
    let in_day = total - days * 86_400 * unit;
    let (secs, sub) = (in_day / unit, in_day % unit);
    let (h, mi, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let elapsed = total / unit;
    // Excel's day 60 is 29 Feb 1900, which never was; day 0 is "0 Jan 1900".
    let (y, mo, d, wd) = if date_1904 {
        let unix = days - 24_107;
        let (y, m, d) = civil(unix);
        (y, m, d, (unix + 4).rem_euclid(7))
    } else if days == 60 {
        (1900, 2, 29, 3)
    } else if days == 0 {
        (1900, 1, 0, 6)
    } else {
        let unix = if days < 60 { days + 1 } else { days } - 25_569;
        let (y, m, d) = civil(unix);
        (y, m, d, (unix + 4).rem_euclid(7))
    };
    let twelve = tokens.iter().any(|t| matches!(t, Tok::AmPm(_)));
    let with_day = tokens.iter().any(|t| matches!(t, Tok::Day(1 | 2)));
    let two = |n: usize, v: i64| if n == 1 { v.to_string() } else { format!("{v:02}") };
    let mut out = String::new();
    for t in tokens {
        match t {
            Tok::Lit(s) => out.push_str(s),
            Tok::Num => {}
            Tok::Year(n) if *n <= 2 => out.push_str(&format!("{:02}", y.rem_euclid(100))),
            Tok::Year(_) => out.push_str(&format!("{y:04}")),
            Tok::Month(n) => {
                let ix = (mo as usize).saturating_sub(1).min(11);
                let full = match (loc.ru, with_day) {
                    (true, true) => MONTHS_RU_GEN[ix],
                    (true, false) => MONTHS_RU[ix],
                    _ => MONTHS_EN[ix],
                };
                match n {
                    1 | 2 => out.push_str(&two(*n, mo.into())),
                    3 if loc.ru => out.push_str(MONTHS_RU_SHORT[ix]),
                    3 => out.push_str(&full[..3]),
                    4 => out.push_str(full),
                    _ => out.extend(full.chars().take(1)),
                }
            }
            Tok::Minute(n) => out.push_str(&two(*n, mi)),
            Tok::Day(n) => {
                let wd = wd as usize;
                match n {
                    1 | 2 => out.push_str(&two(*n, d.into())),
                    3 if loc.ru => out.push_str(DAYS_RU_SHORT[wd]),
                    3 => out.push_str(&DAYS_EN[wd][..3]),
                    _ if loc.ru => out.push_str(DAYS_RU[wd]),
                    _ => out.push_str(DAYS_EN[wd]),
                }
            }
            Tok::Hour(n) => out.push_str(&two(*n, if twelve { (h + 11) % 12 + 1 } else { h })),
            Tok::Second(n) => out.push_str(&two(*n, s)),
            Tok::Frac(n) => {
                out.push(loc.decimal);
                let shown = format!("{sub:0w$}", w = frac_digits);
                out.push_str(&format!("{shown:0<n$}"));
            }
            Tok::AmPm(full) => out.push_str(match (h < 12, full) {
                (true, true) => "AM",
                (false, true) => "PM",
                (true, false) => "A",
                (false, false) => "P",
            }),
            Tok::Elapsed(c, n) => {
                let value = match c {
                    'h' => elapsed / 3600,
                    'm' => elapsed / 60,
                    _ => elapsed,
                };
                out.push_str(&format!("{value:0n$}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en(v: f64, code: &str) -> String {
        format(v, code, false, Locale::EN)
    }

    #[test]
    fn numbers() {
        assert_eq!(en(1234.5, "General"), "1234.5");
        assert_eq!(en(1234.5, "0.00"), "1234.50");
        assert_eq!(en(1234567.891, "#,##0.00"), "1,234,567.89");
        assert_eq!(en(0.256, "0%"), "26%");
        assert_eq!(en(0.256, "0.0%"), "25.6%");
        assert_eq!(en(-5.0, "0"), "-5");
        assert_eq!(en(-5.0, "0;(0)"), "(5)");
        assert_eq!(en(0.0, "0;-0;\"zero\""), "zero");
        assert_eq!(en(12345.0, "0.00E+00"), "1.23E+04");
        assert_eq!(en(1500000.0, "#,##0,\"K\""), "1,500K");
        assert_eq!(en(0.5, "#.##"), ".5");
        assert_eq!(en(7.0, "000"), "007");
        assert_eq!(en(3.1, "0.0#"), "3.1");
        assert_eq!(en(1234.0, "[Red][$$-409]#,##0"), "$1,234");
        assert_eq!(en(42.0, "_(* #,##0_);_(* \\(#,##0\\);_(* \"-\"_);_(@_)"), "42");
        assert_eq!(en(-42.0, "_(* #,##0_);_(* \\(#,##0\\);_(* \"-\"_);_(@_)"), "(42)");
        assert_eq!(en(0.0, "_(* #,##0_);_(* \\(#,##0\\);_(* \"-\"_);_(@_)"), "-");
        assert_eq!(en(-0.001, "0.00"), "0.00");
        assert_eq!(en(1e15, "General"), "1E+15");
        assert_eq!(en(1.0 / 3.0, "General"), "0.333333333");
    }

    #[test]
    fn rounds_like_a_spreadsheet() {
        assert_eq!(en(2.5, "0"), "3");
        assert_eq!(en(0.125, "0.00"), "0.13");
        assert_eq!(en(2.675, "0.00"), "2.68");
        assert_eq!(en(1.005, "0.00"), "1.01");
        assert_eq!(en(0.125, "0%"), "13%");
        assert_eq!(en(9.995, "0.00"), "10.00");
        assert_eq!(en(0.0049, "0.00"), "0.00");
        assert_eq!(en(0.005, "0.00"), "0.01");
        assert_eq!(en(0.5, "0"), "1");
        assert_eq!(en(-2.5, "0"), "-3");
        assert_eq!(en(123456789.5, "#,##0"), "123,456,790");
        assert_eq!(en(1e-20, "0.00"), "0.00");
        assert_eq!(en(2.0 / 3.0, "General"), "0.666666667");
    }

    #[test]
    fn text_conditions_and_odd_input() {
        assert_eq!(en(42.0, "@"), "42");
        assert_eq!(en(42.0, "\"x\"@"), "x42");
        assert_eq!(en(150.0, "[>100]\"big\";[<=100]0"), "big");
        assert_eq!(en(50.0, "[>100]\"big\";[<=100]0"), "50");
        assert_eq!(en(-5.0, "[Red][<0]0;0"), "-5");
        assert_eq!(en(f64::NAN, "0.00"), "#NUM!");
        let long = format!("{}0", "0".repeat(100_000));
        assert_eq!(en(1.5, &long), "1.5");
    }

    #[test]
    fn locale_and_currency() {
        let ru = |v, c| format(v, c, false, Locale::RU);
        assert_eq!(ru(84500.0, "#,##0.00\\ \"₽\""), "84\u{a0}500,00 ₽");
        assert_eq!(ru(84500.0, "#,##0.00 [$₽-419]"), "84\u{a0}500,00 ₽");
        assert_eq!(ru(1234567.0, "# ##0"), "1\u{a0}234\u{a0}567");
        assert_eq!(ru(2.5, "General"), "2,5");
        assert_eq!(builtin(14, Locale::RU), Some("dd.mm.yyyy"));
    }

    #[test]
    fn dates_and_times() {
        // 2026-01-05 (a Monday) is serial 46027.
        assert_eq!(en(46027.0, "dd.mm.yyyy"), "05.01.2026");
        assert_eq!(en(46027.0, "m/d/yyyy"), "1/5/2026");
        assert_eq!(en(46027.0, "d-mmm-yy"), "5-Jan-26");
        assert_eq!(en(46027.0, "dddd, mmmm d"), "Monday, January 5");
        assert_eq!(format(46027.0, "d mmmm yyyy", false, Locale::RU), "5 января 2026");
        assert_eq!(format(46027.0, "mmmm yyyy", false, Locale::RU), "Январь 2026");
        assert_eq!(en(46027.75, "h:mm AM/PM"), "6:00 PM");
        assert_eq!(en(46027.75, "hh:mm:ss"), "18:00:00");
        assert_eq!(en(1.5, "[h]:mm"), "36:00");
        assert_eq!(en(0.000_5, "mm:ss.0"), "00:43.2");
        assert_eq!(en(60.0, "yyyy-mm-dd"), "1900-02-29");
        assert_eq!(en(61.0, "yyyy-mm-dd"), "1900-03-01");
        assert_eq!(en(1.0, "yyyy-mm-dd"), "1900-01-01");
        assert_eq!(format(0.0, "yyyy-mm-dd", true, Locale::EN), "1904-01-01");
        assert!(is_date("dd.mm.yyyy;@"));
        assert!(is_date("[$-F800]dddd\\,\\ mmmm\\ dd\\,\\ yyyy"));
        assert!(!is_date("#,##0.00\\ \"₽\""));
        assert!(!is_date("General"));
    }
}
