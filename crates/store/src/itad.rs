//! Price history from IsThereAnyDeal's public API (https://docs.isthereanydeal.com).
//! Each user supplies their own free API key. Data is shown unmodified and
//! credited to IsThereAnyDeal, as its terms ask.

use crate::{Error, Result};
use model::AppId;
use serde::Deserialize;

const API: &str = "https://api.isthereanydeal.com";
/// IsThereAnyDeal's shop id for Steam.
const STEAM_SHOP: u32 = 61;

#[derive(Debug, Clone)]
pub struct PricePoint {
    /// Unix seconds.
    pub time: u64,
    pub price: f64,
    pub regular: f64,
    pub cut: u32,
}

#[derive(Debug, Clone)]
pub struct PriceHistory {
    pub points: Vec<PricePoint>,
    pub currency: String,
    /// All-time low on Steam: (price, unix time).
    pub low: Option<(f64, u64)>,
    pub url: Option<String>,
}

pub async fn history(http: &reqwest::Client, key: &str, app: AppId, country: &str) -> Result<PriceHistory> {
    let key = key.trim();
    if key.is_empty() || app == 0 {
        return Err(Error::NotFound(app));
    }
    let lookup: Lookup = http
        .get(format!("{API}/games/lookup/v1"))
        .query(&[("key", key), ("appid", &app.to_string())])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let game = lookup.game.filter(|_| lookup.found).ok_or(Error::NotFound(app))?;
    let since = "2015-01-01T00:00:00Z";
    let country = country.to_uppercase();
    let raw: Vec<RawLog> = http
        .get(format!("{API}/games/history/v2"))
        .query(&[("key", key), ("id", &game.id), ("country", &country), ("shops", &STEAM_SHOP.to_string()), ("since", since)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let lows: Vec<RawLow> = http
        .post(format!("{API}/games/storelow/v2"))
        .query(&[("key", key), ("country", &country), ("shops", &STEAM_SHOP.to_string())])
        .json(&[&game.id])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(project_history(raw, lows, game.urls.map(|u| u.game), now))
}

fn project_history(raw: Vec<RawLog>, lows: Vec<RawLow>, url: Option<String>, now: u64) -> PriceHistory {
    let mut quotes: Vec<_> = raw
        .into_iter()
        .filter_map(|r| {
            let time = parse_time(r.timestamp.as_deref()?)?;
            if time > now {
                return None;
            }
            let deal = r.deal?;
            let price = deal.price?;
            price.quoted_amount()?;
            Some((time, price, deal.regular, deal.cut))
        })
        .collect();
    quotes.sort_by_key(|quote| quote.0);

    // Both requests use the same country. Compare denominations against the
    // newest dated quote, not response order or the denomination of a low.
    let currency = match quotes.last() {
        Some((time, price, _, _))
            if !quotes.iter().rev().take_while(|q| q.0 == *time).any(|q| q.1.currency != price.currency) =>
        {
            price.currency.clone()
        }
        _ => String::new(),
    };
    let points = quotes
        .into_iter()
        .filter_map(|(time, price, regular, cut)| {
            let regular = regular?;
            if price.currency != currency || regular.currency != currency {
                return None;
            }
            Some(PricePoint { time, price: price.quoted_amount()?, regular: regular.quoted_amount()?, cut })
        })
        .collect();
    let low = if currency.is_empty() {
        None
    } else {
        lows.into_iter().flat_map(|l| l.lows).find_map(|l| {
            let price = l.price?;
            if l.shop.id != STEAM_SHOP || price.currency != currency {
                return None;
            }
            let amount = price.quoted_amount()?;
            let time = parse_time(l.timestamp.as_deref()?)?;
            (time <= now).then_some((amount, time))
        })
    };
    PriceHistory { points, currency, low, url }
}

/// "2022-12-27T11:21:08+01:00" -> unix seconds (UTC).
fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    if !s.is_ascii() {
        return None;
    }
    let (date, rest) = s.split_once('T')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let max_day = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > max_day {
        return None;
    }
    let time = rest.get(..8)?;
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t.next()?.parse().ok()?;
    if t.next().is_some() || !(0..=23).contains(&hh) || !(0..=59).contains(&mm) || !(0..=60).contains(&ss) {
        return None;
    }
    let mut tz = rest.get(8..).unwrap_or("");
    if let Some(frac) = tz.strip_prefix('.') {
        let digits = frac.bytes().take_while(|b| b.is_ascii_digit()).count();
        tz = &frac[digits..];
    }
    let offset = if tz.is_empty() || tz.eq_ignore_ascii_case("Z") {
        0
    } else if let Some(body) = tz.strip_prefix('+').or_else(|| tz.strip_prefix('-')) {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let (off_h, off_m) = if body.len() == 5 && body.as_bytes()[2] == b':' {
            (body[..2].parse::<i64>().ok()?, body[3..5].parse::<i64>().ok()?)
        } else if body.len() == 4 {
            (body[..2].parse::<i64>().ok()?, body[2..4].parse::<i64>().ok()?)
        } else {
            return None;
        };
        if !(0..=23).contains(&off_h) || !(0..=59).contains(&off_m) {
            return None;
        }
        sign * (off_h * 3600 + off_m * 60)
    } else {
        return None;
    };
    // Days from civil (Howard Hinnant).
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era.checked_mul(146_097)?.checked_add(doe)?.checked_sub(719_468)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hh * 3600 + mm * 60 + ss)?
        .checked_sub(offset)?;
    u64::try_from(secs).ok()
}

#[derive(Deserialize)]
struct Lookup {
    #[serde(default)]
    found: bool,
    game: Option<Game>,
}
#[derive(Deserialize)]
struct Game {
    id: String,
    urls: Option<Urls>,
}
#[derive(Deserialize)]
struct Urls {
    game: String,
}
#[derive(Deserialize)]
struct RawLog {
    timestamp: Option<String>,
    deal: Option<RawDeal>,
}
#[derive(Deserialize)]
struct RawDeal {
    price: Option<Money>,
    regular: Option<Money>,
    #[serde(default)]
    cut: u32,
}
#[derive(Deserialize)]
struct Money {
    amount: Option<f64>,
    #[serde(default)]
    currency: String,
}

impl Money {
    fn quoted_amount(&self) -> Option<f64> {
        let amount = self.amount?;
        (amount.is_finite()
            && amount >= 0.0
            && self.currency.len() == 3
            && self.currency.bytes().all(|b| b.is_ascii_uppercase()))
        .then_some(amount)
    }
}
#[derive(Deserialize)]
struct RawLow {
    #[serde(default)]
    lows: Vec<RawShopLow>,
}
#[derive(Deserialize)]
struct RawShopLow {
    shop: Shop,
    price: Option<Money>,
    timestamp: Option<String>,
}
#[derive(Deserialize)]
struct Shop {
    id: u32,
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_iso_times() {
        assert_eq!(super::parse_time("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(super::parse_time("2022-12-27T11:21:08+01:00"), Some(1_672_136_468));
        assert_eq!(super::parse_time("2022-12-27T11:21:08.456+01:00"), Some(1_672_136_468));
        assert_eq!(super::parse_time("2022-12-27T10:21:08.999Z"), Some(1_672_136_468));
    }

    #[test]
    fn rejects_malformed_non_ascii_and_overflow_iso_times_without_panicking() {
        for bad in [
            "",
            "not-a-date",
            "2022-12-27T11:21:中文",
            "2022-12-27T11:21:08+中文",
            "999999999999999-01-01T00:00:00Z",
            "2022-13-01T00:00:00Z",
            "2022-00-01T00:00:00Z",
            "2022-12-27T25:00:00Z",
            "2022-12-27T11:21:08+29:00",
            "2022-12-27T11:21:08garbage",
        ] {
            assert_eq!(super::parse_time(bad), None, "expected None for malformed timestamp {bad:?}");
        }
    }

    fn project(log: &str, lows: &str) -> super::PriceHistory {
        super::project_history(
            serde_json::from_str(log).expect("synthetic history payload"),
            serde_json::from_str(lows).expect("synthetic low payload"),
            None,
            super::parse_time("2024-07-01T00:00:00Z").unwrap(),
        )
    }

    #[test]
    fn history_and_steam_low_share_the_newest_dated_quote_currency() {
        let history = project(r#"[
            {"timestamp":"2024-06-04T00:00:00Z","deal":{"price":{"amount":12,"currency":"EUR"},"regular":{"amount":24,"currency":"EUR"},"cut":50}},
            {"timestamp":"2024-06-02T01:00:00+01:00","deal":{"price":{"amount":18,"currency":"EUR"},"regular":{"amount":24,"currency":"EUR"},"cut":25}},
            {"timestamp":"2024-05-01T00:00:00Z","deal":{"price":{"amount":30,"currency":"USD"},"regular":{"amount":30,"currency":"USD"}}},
            {"timestamp":"2024-06-03T00:00:00Z","deal":{"price":{"amount":8,"currency":"EUR"},"regular":{"amount":22,"currency":"USD"},"cut":60}},
            {"timestamp":"2024-02-30T00:00:00Z","deal":{"price":{"amount":3,"currency":"EUR"},"regular":{"amount":22,"currency":"EUR"}}},
            {"timestamp":"2025-01-01T00:00:00Z","deal":{"price":{"amount":1,"currency":"JPY"},"regular":{"amount":22,"currency":"JPY"},"cut":95}},
            {"timestamp":"invalid","deal":{"price":{"amount":2,"currency":"GBP"},"regular":{"amount":42,"currency":"GBP"}}}
        ]"#, r#"[{"lows":[
            {"shop":{"id":61},"price":{"amount":2,"currency":"USD"},"timestamp":"2024-06-01T00:00:00Z"},
            {"shop":{"id":62},"price":{"amount":1,"currency":"EUR"},"timestamp":"2024-06-01T00:00:00Z"},
            {"shop":{"id":61},"price":{"amount":1,"currency":"EUR"},"timestamp":"invalid"},
            {"shop":{"id":61},"price":{"amount":1,"currency":"EUR"},"timestamp":"2025-06-01T00:00:00Z"},
            {"shop":{"id":61},"price":{"amount":10,"currency":"EUR"},"timestamp":"2018-06-01T00:00:00Z"}
        ]}]"#);
        assert_eq!(history.currency, "EUR");
        let values: Vec<_> = history.points.iter().map(|p| (p.time, p.price, p.regular, p.cut)).collect();
        assert_eq!(values, [
            (super::parse_time("2024-06-02T00:00:00Z").unwrap(), 18.0, 24.0, 25),
            (super::parse_time("2024-06-04T00:00:00Z").unwrap(), 12.0, 24.0, 50),
        ]);
        assert_eq!(history.low, Some((10.0, super::parse_time("2018-06-01T00:00:00Z").unwrap())));
    }

    #[test]
    fn absent_quotes_do_not_poison_valid_rows_or_become_zero() {
        let history = project(r#"[
            {"timestamp":"2024-06-04T00:00:00Z","deal":{"price":{"amount":0,"currency":"CAD"},"regular":{"amount":12,"currency":"CAD"},"cut":100}},
            {"timestamp":"2024-06-05T00:00:00Z","deal":{"price":{"currency":"CAD"},"regular":{"amount":12,"currency":"CAD"}}},
            {"timestamp":"2024-06-06T00:00:00Z","deal":{"regular":{"amount":12,"currency":"CAD"}}},
            {"timestamp":"2024-06-07T00:00:00Z","deal":{"price":{"amount":null,"currency":"CAD"},"regular":{"amount":12,"currency":"CAD"}}},
            {"timestamp":"2024-06-08T00:00:00Z","deal":{"price":{"amount":9,"currency":"CAD"}}},
            {"timestamp":"2024-06-09T00:00:00Z","deal":null}
        ]"#, r#"[{"lows":[
            {"shop":{"id":61},"price":{"currency":"CAD"},"timestamp":"2024-06-01T00:00:00Z"},
            {"shop":{"id":61},"price":{"amount":0,"currency":"USD"},"timestamp":"2024-06-01T00:00:00Z"},
            {"shop":{"id":61},"price":{"amount":0,"currency":"CAD"}}
        ]}]"#);
        assert_eq!(history.currency, "CAD");
        assert_eq!(history.points.iter().map(|p| p.price).collect::<Vec<_>>(), [0.0]);
        assert_eq!(history.low, None);
    }

    #[test]
    fn low_without_an_unambiguous_market_denomination_is_not_exposed() {
        let lows = r#"[{"lows":[{"shop":{"id":61},"price":{"amount":11,"currency":"EUR"},"timestamp":"2024-06-01T00:00:00Z"}]}]"#;
        let empty = project("[]", lows);
        assert!(empty.currency.is_empty());
        assert!(empty.points.is_empty());
        assert_eq!(empty.low, None);
        let ambiguous = project(r#"[
            {"timestamp":"2024-06-01T00:00:00Z","deal":{"price":{"amount":12,"currency":"EUR"},"regular":{"amount":12,"currency":"EUR"}}},
            {"timestamp":"2024-06-01T01:00:00+01:00","deal":{"price":{"amount":14,"currency":"USD"},"regular":{"amount":14,"currency":"USD"}}}
        ]"#, lows);
        assert!(ambiguous.currency.is_empty());
        assert!(ambiguous.points.is_empty());
        assert_eq!(ambiguous.low, None);
    }
}
