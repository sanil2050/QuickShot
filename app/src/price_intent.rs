//! Parse an explicit price-filter request locally, without using model-supplied bounds.
const ASK: &str = "Give two increasing prices, for example 'filter price from 500 to 2000'.";

fn tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '₹' => out.push_str(" inr "),
            '$' => out.push_str(" usd "),
            '-' | '–' | '—' => out.push_str(" - "),
            '’' => out.push('\''),
            _ => out.push(ch.to_ascii_lowercase()),
        }
    }
    out
}

fn units(word: &str) -> Option<&'static str> {
    match word {
        "inr" | "rs" | "rupee" | "rupees" => Some("INR"),
        "usd" | "dollar" | "dollars" => Some("USD"),
        _ if word
            .strip_prefix("rs")
            .or_else(|| word.strip_prefix("inr"))
            .is_some_and(|x| {
                x.trim_start_matches('.')
                    .starts_with(|c: char| c.is_ascii_digit())
            }) =>
        {
            Some("INR")
        }
        _ => None,
    }
}

pub fn currency(text: &str) -> Option<&'static str> {
    tokens(text)
        .split_whitespace()
        .find_map(|w| units(w.trim_matches(['.', ',', ':'])))
}

fn amount(raw: &str) -> Option<u64> {
    let n = ["rs.", "rs", "inr"]
        .iter()
        .find_map(|p| raw.strip_prefix(p))
        .unwrap_or(raw);
    if let Some(k) = n.strip_suffix('k') {
        let (whole, frac) = k.split_once('.').unwrap_or((k, ""));
        if frac.len() > 3
            || !whole
                .bytes()
                .chain(frac.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let scaled = whole.parse::<u64>().ok()?.checked_mul(1000)?;
        let extra = if frac.is_empty() {
            0
        } else {
            frac.parse::<u64>().ok()? * 10u64.pow(3 - frac.len() as u32)
        };
        return scaled.checked_add(extra);
    }
    let groups: Vec<_> = n.split(',').collect();
    if groups
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if groups.len() > 1 {
        let last = groups.len() - 1;
        let size = if groups.len() > 2 && groups[1].len() == 2 {
            2
        } else {
            3
        };
        if groups[last].len() != 3
            || groups[0].len() > size
            || groups[1..last].iter().any(|x| x.len() != size)
        {
            return None;
        }
    }
    groups.concat().parse().ok()
}

// Recognize common spoken amounts when Live sends words instead of digits.
// Unrecognized compound numbers stay intact and fail the two-bound grammar.
fn spoken_amounts(words: &[&str]) -> Vec<String> {
    const SMALL: [&str; 21] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    let mut out = Vec::new();
    let mut it = words.iter().copied().peekable();
    while let Some(w) = it.next() {
        let factor = match it.peek().copied() {
            Some("hundred") => 100,
            Some("thousand") => 1_000,
            Some("lakh") => 100_000,
            _ => 1,
        };
        let val = SMALL
            .iter()
            .position(|s| *s == w)
            .map(|v| v as u64)
            .or_else(|| match w {
                "thirty" => Some(30),
                "forty" => Some(40),
                "fifty" => Some(50),
                "sixty" => Some(60),
                "seventy" => Some(70),
                "eighty" => Some(80),
                "ninety" => Some(90),
                _ if factor > 1 && w.bytes().all(|b| b.is_ascii_digit()) => w.parse().ok(),
                _ => None,
            });
        if let Some(n) = val.and_then(|v| v.checked_mul(factor)) {
            if factor > 1 {
                it.next();
            }
            out.push(n.to_string());
        } else {
            out.push(w.to_string());
        }
    }
    out
}

/// None means unrelated. An explicit but unsafe or incomplete request must be
/// surfaced to the user instead of falling through to a web search.
pub fn parse(text: &str) -> Option<Result<(u64, u64), String>> {
    let normalized = tokens(text);
    let mut words: Vec<_> = normalized
        .split_whitespace()
        .map(|s| s.trim_end_matches(['.', ',', ':', '!', '?']))
        .filter(|s| !s.is_empty())
        .collect();
    let has_price = words
        .iter()
        .any(|w| matches!(*w, "price" | "prices" | "priced" | "budget"));
    let filter = words.iter().any(|w| matches!(*w, "filter" | "filters"));
    let range = words
        .iter()
        .any(|w| matches!(*w, "between" | "range" | "from" | "minimum" | "min" | "-"));
    if !(has_price
        && (filter
            || range
            || words
                .iter()
                .any(|w| w.starts_with(|c: char| c.is_ascii_digit())))
        || filter && range)
    {
        return None;
    }
    // Keep explicit site names out of the number grammar. The dispatcher
    // independently checks any named site against the actual top document.
    let sites = [
        "amazon", "flipkart", "myntra", "meesho", "ajio", "ebay", "walmart",
    ];
    if words.iter().filter(|w| sites.contains(w)).count() > 1 {
        return Some(Err(ASK.into()));
    }
    if let Some(i) = words.iter().position(|w| sites.contains(w)) {
        if i > 0 && matches!(words[i - 1], "on" | "in" | "at" | "for") {
            words.drain(i - 1..=i);
        } else {
            words.remove(i);
        }
    }
    let first = words
        .iter()
        .find(|w| !matches!(**w, "now" | "please" | "can" | "could" | "would" | "you"))?;
    if !matches!(
        *first,
        "set"
            | "apply"
            | "add"
            | "put"
            | "change"
            | "use"
            | "select"
            | "show"
            | "filter"
            | "filters"
            | "price"
            | "prices"
            | "budget"
            | "minimum"
            | "min"
            | "don't"
            | "do"
            | "never"
    ) {
        return None;
    }
    let invalid = || Some(Err(ASK.to_string()));
    if text.len() > 256 || text.chars().any(char::is_control) || text.trim().ends_with('?') {
        return invalid();
    }
    let unit = currency(text);
    if words
        .iter()
        .filter_map(|w| units(w))
        .any(|u| Some(u) != unit)
    {
        return Some(Err("Use the same currency for both price limits.".into()));
    }
    words.retain(|w| {
        !matches!(
            *w,
            "rs" | "inr" | "usd" | "rupee" | "rupees" | "dollar" | "dollars"
        )
    });
    let spoken = spoken_amounts(&words);
    let words = spoken.iter().map(String::as_str).collect::<Vec<_>>();
    let Some(i) = words.iter().position(|w| amount(w).is_some()) else {
        return invalid();
    };
    if words[..i].iter().any(|w| {
        !matches!(
            *w,
            "now"
                | "please"
                | "can"
                | "could"
                | "would"
                | "you"
                | "set"
                | "apply"
                | "add"
                | "put"
                | "change"
                | "use"
                | "select"
                | "show"
                | "me"
                | "a"
                | "an"
                | "the"
                | "these"
                | "this"
                | "it"
                | "to"
                | "of"
                | "by"
                | "for"
                | "on"
                | "in"
                | "where"
                | "is"
                | "results"
                | "items"
                | "products"
                | "with"
                | "filter"
                | "filters"
                | "price"
                | "prices"
                | "priced"
                | "budget"
                | "range"
                | "between"
                | "from"
                | "min"
                | "minimum"
                | "at"
        )
    }) {
        return invalid();
    }
    let tail = &words[i..];
    let [lo, rest @ ..] = tail else {
        return invalid();
    };
    let rest = match rest {
        ["and" | "to" | "-" | "through", rest @ ..] => rest,
        ["max" | "maximum", ..] => rest,
        _ => return invalid(),
    };
    let rest = match rest {
        ["max" | "maximum", "price", rest @ ..] | ["max" | "maximum", rest @ ..] => rest,
        _ => rest,
    };
    let [hi, suffix @ ..] = rest else {
        return invalid();
    };
    if !matches!(
        suffix,
        [] | ["please"] | ["for", "me"] | ["for", "me", "please"]
    ) {
        return invalid();
    }
    match (amount(lo), amount(hi)) {
        (Some(a), Some(b)) if a < b => Some(Ok((a, b))),
        _ => invalid(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spoken_and_typed_ranges() {
        for s in [
            "Apply filter for price in between 500 and 2000.",
            "Please set the price range to ₹500–₹2,000",
            "Filter price from Rs.500 to Rs. 2000",
            "Filter between 500 and 2k",
            "Set the price filter between five hundred and two thousand rupees",
            "Filter by price from ₹500 to ₹2000 on Flipkart",
            "Set minimum price 500 and maximum price 2000",
            "Price filter $500-$2,000, please.",
            "Now apply a price filter of 500 to 2000 for me.",
        ] {
            assert_eq!(parse(s), Some(Ok((500, 2000))), "{s}");
        }
        assert_eq!(currency("Rs.500 to 2000"), Some("INR"));
        assert_eq!(currency("$500 - 2000"), Some("USD"));
        assert_eq!(
            parse("Filter by price 1.5k to 1,00,000"),
            Some(Ok((1500, 100000)))
        );
    }
    #[test]
    fn unrelated_and_unsafe_requests() {
        for s in [
            "Search for phones between 500 and 2000",
            "Open price filters",
            "Filter dates from January to March in Excel",
            "Search for price filter 10-20",
            "What is the price range between 50 and 100?",
        ] {
            assert!(parse(s).is_none_or(|r| r.is_err()), "{s}");
        }
        for s in [
            "Don't filter price 100 to 500",
            "Price filter between",
            "Set price range 100 to 90",
            "Apply price filter 50-50",
            "Filter price -5 to 20",
            "Filter price 10 to 20 to 30",
            "Filter price 5,00 to 900",
            "Filter price $10 to ₹20",
            "Price filter 10.99 to 20",
            "Set price 99999999999999999999 to 1000000000000000000000",
            "Price filter 5 to 20 and buy",
        ] {
            assert!(matches!(parse(s), Some(Err(_))), "{s}");
        }
    }
}
