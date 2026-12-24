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
    let mut currency = String::new();
    let mut points: Vec<PricePoint> = raw
        .into_iter()
        .filter_map(|r| {
            let deal = r.deal?;
            currency = deal.price.currency.clone();
            Some(PricePoint { time: parse_time(&r.timestamp)?, price: deal.price.amount, regular: deal.regular.amount, cut: deal.cut })
        })
        .collect();
    points.sort_by_key(|p| p.time);
    let low = lows.into_iter().flat_map(|l| l.lows).find(|l| l.shop.id == STEAM_SHOP).map(|l| (l.price.amount, parse_time(&l.timestamp).unwrap_or(0)));
    Ok(PriceHistory { points, currency, low, url: game.urls.map(|u| u.game) })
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
    Some(secs.max(0) as u64)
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
    timestamp: String,
    deal: Option<RawDeal>,
}
#[derive(Deserialize)]
struct RawDeal {
    price: Money,
    regular: Money,
    #[serde(default)]
    cut: u32,
}
#[derive(Deserialize)]
struct Money {
    amount: f64,
    #[serde(default)]
    currency: String,
}
#[derive(Deserialize)]
struct RawLow {
    #[serde(default)]
    lows: Vec<RawShopLow>,
}
#[derive(Deserialize)]
struct RawShopLow {
    shop: Shop,
    price: Money,
    timestamp: String,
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
}
