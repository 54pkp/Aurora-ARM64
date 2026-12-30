//! Independent public PackageDetails evidence. Never substitute individual for initial.
use model::AppId;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageQuery {
    pub(crate) app: AppId,
    pub(crate) package: u32,
    pub(crate) market: String,
    pub(crate) language: String,
    pub(crate) currency: String,
    pub(crate) final_amount: u64,
}

impl PackageQuery {
    pub(super) fn from_row(app: AppId, package: u32, market: &str, language: &str,
        currency: &str, final_amount: u64) -> Self {
        Self { app, package, market: market.into(), language: language.into(),
            currency: currency.into(), final_amount }
    }
    pub fn package_id(&self) -> u32 { self.package }
    pub(crate) fn matches_locale(&self, market: &str, language: &str) -> bool {
        self.market.eq_ignore_ascii_case(market) && self.language.eq_ignore_ascii_case(language)
    }
}

/// Confirmed package-only comparison metadata, not checkout authority.
/// Apps are package membership only, never inferred component prices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackagePrice {
    query: PackageQuery,
    initial: u64,
    discount_percent: u8,
    included_apps: Vec<(AppId, String)>,
    membership_complete: bool,
}

impl PackagePrice {
    pub fn matches(&self, query: &PackageQuery) -> bool { &self.query == query }
    pub fn initial(&self) -> u64 { self.initial }
    pub fn discount_percent(&self) -> u8 { self.discount_percent }
    pub fn included_apps(&self) -> &[(AppId,String)] { &self.included_apps }
    pub fn membership_complete(&self) -> bool { self.membership_complete }

    pub(crate) fn decode(query: &PackageQuery, value: &Value) -> Option<Self> {
        let package = query.package.to_string();
        let envelope = value.get(package.as_str())?;
        if envelope.get("success")?.as_bool() != Some(true) { return None; }
        let data = envelope.get("data")?;
        let apps = data.get("apps")?.as_array()?;
        if !apps.iter().any(|app| app.get("id").and_then(Value::as_u64) == Some(u64::from(query.app))) {
            return None;
        }
        let price = data.get("price")?;
        let currency = price.get("currency")?.as_str()?;
        let initial = price.get("initial")?.as_u64()?;
        let final_amount = price.get("final")?.as_u64()?;
        let discount_percent = u8::try_from(price.get("discount_percent")?.as_u64()?).ok()?;
        if !currency.eq_ignore_ascii_case(&query.currency) || final_amount != query.final_amount
            || !valid_terms(initial, final_amount, discount_percent) {
            return None;
        }
        // Individual is a distinct aggregate; do not use it or allocate a price
        // to any app. Only show finite, named, unambiguous provider members.
        const MAX_MEMBERS: usize = 64;
        let mut included_apps = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut ambiguous = std::collections::HashSet::new();
        for app in apps.iter().take(MAX_MEMBERS) {
            let Some(id) = app.get("id").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok())
                .filter(|&id| id != 0) else { continue; };
            if !seen.insert(id) {
                ambiguous.insert(id);
                continue;
            }
            let Some(name) = app.get("name").and_then(Value::as_str).map(crate::html::text)
                .filter(|name| !name.trim().is_empty() && name.chars().count() <= 180)
                else { continue; };
            included_apps.push((id, name));
        }
        included_apps.retain(|(id, _)| !ambiguous.contains(id));
        let membership_complete = apps.len() == included_apps.len();
        Some(Self { query: query.clone(), initial, discount_percent, included_apps, membership_complete })
    }
}

// Provider integer rounding may differ by one percentage point. Refuse a
// materially contradictory promotion rather than claim an arbitrary discount.
fn valid_terms(initial: u64, final_amount: u64, discount: u8) -> bool {
    if initial > i64::MAX as u64 || initial < final_amount || discount > 100
        || ((initial == final_amount) != (discount == 0)) { return false; }
    if initial == 0 { return final_amount == 0 && discount == 0; }
    let exact = (u128::from(initial - final_amount) * 100) / u128::from(initial);
    exact.abs_diff(u128::from(discount)) <= 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn query() -> PackageQuery { PackageQuery::from_row(42, 99, "US", "english", "USD", 1000) }
    fn fixture() -> Value { json!({"99":{"success":true,"data":{
        "apps":[{"id":42,"name":"Game"},{"id":43,"name":"Extra"}],
        "price":{"currency":"USD","initial":2000,"final":1000,"discount_percent":50,"individual":8000}
    }}}) }
    #[test]
    fn m25b_package_terms_reject_inconsistent_discount() {
        assert!(valid_terms(2000,1000,50));
        assert!(valid_terms(1999,1000,50));
        assert!(valid_terms(0,0,0));
        assert!(!valid_terms(2000,1000,90));
        assert!(!valid_terms(1000,1000,50));
        assert!(!valid_terms(999,1000,0));
        assert!(!valid_terms(u64::MAX,0,100));
    }
    #[test]
    fn w53_package_membership_keeps_verified_rows_and_is_bounded() {
        let mut value = fixture();
        let rows: Vec<_> = (42..55).map(|id| json!({"id":id,"name":format!("Member {id}")})).collect();
        value["99"]["data"]["apps"] = json!(rows);
        let decode = |v: &Value| PackagePrice::decode(&query(), v).unwrap();
        let complete = decode(&value);
        assert!(complete.membership_complete());
        assert_eq!(complete.included_apps().len(), 13);
        value["99"]["data"]["apps"][1]["name"] = json!("");
        let partial = decode(&value);
        assert!(!partial.membership_complete());
        assert_eq!(partial.included_apps().len(), 12);
        assert!(partial.included_apps().iter().any(|(id, _)| *id == 54));
        value["99"]["data"]["apps"][2]["id"] = json!(42);
        let ambiguous = decode(&value);
        assert!(!ambiguous.included_apps().iter().any(|(id, _)| *id == 42));
        value["99"]["data"]["apps"] = json!([{"id":42}]);
        let unavailable = decode(&value);
        assert!(!unavailable.membership_complete() && unavailable.included_apps().is_empty());
        value["99"]["data"]["apps"] = json!((42..120)
            .map(|id| json!({"id":id,"name":format!("Member {id}")})).collect::<Vec<_>>());
        let capped = decode(&value);
        assert_eq!(capped.included_apps().len(), 64);
        assert!(!capped.membership_complete());
    }

    #[test]
    fn m25b_package_evidence_binds_exact_envelope_app_currency_and_final() {
        let q = query(); let v = fixture();
        let p = PackagePrice::decode(&q,&v).unwrap();
        assert_eq!((p.initial,p.discount_percent),(2000,50));
        assert_eq!(p.included_apps,[(42,"Game".to_owned()),(43,"Extra".to_owned())]);
        assert!(p.matches(&q) && p.membership_complete());
        for (field, bad) in [("currency",json!("EUR")),("final",json!(999)),
            ("initial",json!(null)),("discount_percent",json!(101))] {
            let mut bad_v = v.clone(); bad_v["99"]["data"]["price"][field] = bad;
            assert!(PackagePrice::decode(&q,&bad_v).is_none());
        }
        let mut bad = v.clone(); bad["99"]["data"]["apps"][0]["id"]=json!(100);
        assert!(PackagePrice::decode(&q,&bad).is_none());
        assert!(PackagePrice::decode(&PackageQuery{package:98,..q.clone()},&v).is_none());
        assert!(!p.matches(&PackageQuery{language:"schinese".into(),..q.clone()}));
        assert!(!p.matches(&PackageQuery{market:"DE".into(),..q.clone()}));
        assert!(!p.matches(&PackageQuery{final_amount:999,..q}));
    }
}
