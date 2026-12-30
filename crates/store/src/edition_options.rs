//! Browse-only package editions from the existing AppDetails response.
//! Nothing here selects a cart target or proves checkout eligibility.

mod offer;
mod package;
pub use package::{PackagePrice, PackageQuery};

use crate::{RawDetails, html};
use model::AppId;
use serde_json::Value;
use std::collections::HashMap;

/// Regional terms shown for comparison only; not a checkout quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditionPrice {
    pub final_in_minor_units: u64,
    pub currency: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditionPackage {
    pub package_id: u32,
    /// The provider's localized option caption, not a parsed price.
    pub name: Option<String>,
    pub price: Option<EditionPrice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditionGroup {
    /// A provider group key where supplied; no inferred "default" group.
    pub key: Option<String>,
    pub title: Option<String>,
    pub packages: Vec<EditionPackage>,
}

#[derive(Clone, Debug, Default)]
pub struct EditionOptions {
    scope: Option<Scope>,
    groups: Vec<EditionGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    app_id: AppId,
    market: String,
    currency: String,
    language: String,
}

impl Scope {
    fn new(app_id: AppId, market: &str, currency: &str, language: &str) -> Option<Self> {
        let market = market.trim();
        let currency = currency.trim();
        (app_id != 0
            && market.len() == 2
            && market.bytes().all(|c| c.is_ascii_alphabetic())
            && currency.len() == 3
            && currency.bytes().all(|c| c.is_ascii_alphabetic())
            && !language.is_empty() && language.len() <= 32
            && language.bytes().all(|c| c.is_ascii_alphabetic() || c == b'-'))
        .then(|| Self {
            app_id,
            market: market.to_ascii_uppercase(),
            currency: currency.to_ascii_uppercase(),
            language: language.to_ascii_lowercase(),
        })
    }
}

impl EditionOptions {
    /// Expose the rows only to the current view for the matching AppID,
    /// market and currency. This does not establish live availability.
    pub fn for_current(
        &self,
        app_id: AppId,
        market: &str,
        currency: &str,
    ) -> Option<&[EditionGroup]> {
        let scope = self.scope.as_ref()?;
        (scope.app_id == app_id
            && scope.market.eq_ignore_ascii_case(market.trim())
            && scope.currency.eq_ignore_ascii_case(currency.trim())
            && !self.groups.is_empty())
        .then_some(self.groups.as_slice())
    }

    /// Only make a request from an independently quoted, unique package row
    /// of the same app, country, language and denomination.
    pub fn package_query(&self, app_id: AppId, market: &str, currency: &str,
        language: &str, package_id: u32) -> Option<PackageQuery> {
        let scope = self.scope.as_ref()?;
        if !scope.language.eq_ignore_ascii_case(language) { return None; }
        let row = self.for_current(app_id, market, currency)?.iter()
            .flat_map(|g| &g.packages).find(|p| p.package_id == package_id)?;
        let final_amount = row.price.as_ref()?.amount_for_currency(currency)?;
        Some(PackageQuery::from_row(app_id, package_id, &scope.market, &scope.language,
            &scope.currency, final_amount))
    }

    // Only called after selecting the exact successful AppDetails envelope.
    // Its request/cache key already includes AppID, country and language.
    pub(crate) fn from_app_details(app_id: AppId, market: &str, language: &str, details: &RawDetails) -> Self {
        // If the payload also declares an ID, it must agree with the envelope.
        if !details.steam_appid.is_null()
            && unsigned(&details.steam_appid) != Some(u64::from(app_id))
        {
            return Self::default();
        }
        let Some(currency) = details.price_overview.as_ref().map(|p| p.currency.as_str())
        else {
            return Self::default();
        };
        let Some(scope) = Scope::new(app_id, market, currency, language) else {
            return Self::default();
        };

        // Do not pick a winner among repeated identities. Retain both the
        // provider group order and option order for the unambiguous rows.
        let mut occurrences = HashMap::<u32, usize>::new();
        for sub in details.package_groups.iter().flat_map(|g| &g.subs) {
            if sub.packageid != 0 {
                *occurrences.entry(sub.packageid).or_default() += 1;
            }
        }
        let groups = details
            .package_groups
            .iter()
            .filter_map(|group| {
                let packages = group
                    .subs
                    .iter()
                    .filter(|sub| occurrences.get(&sub.packageid) == Some(&1))
                    .map(|sub| EditionPackage {
                        package_id: sub.packageid,
                        name: provider_text(&sub.option_text),
                        price: offer::from_app_details_row(sub, &scope.currency),
                    })
                    .collect::<Vec<_>>();
                (!packages.is_empty()).then(|| EditionGroup {
                    key: nonempty(group.name.trim()),
                    title: provider_text(&group.title),
                    packages,
                })
            })
            .collect();
        Self {
            scope: Some(scope),
            groups,
        }
    }
}

fn nonempty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

fn provider_text(value: &Value) -> Option<String> {
    let plain = html::text(value.as_str()?);
    nonempty(plain.trim())
}

/// Missing, null, negative, non-numeric and other malformed values have no
/// amount. In particular, the only way to produce zero is an explicit zero.
pub(crate) fn unsigned(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(data: Value, market: &str) -> EditionOptions {
        let raw: RawDetails = serde_json::from_value(data).unwrap();
        EditionOptions::from_app_details(42, market, "english", &raw)
    }

    #[test]
    fn m25b_only_confirmed_same_locale_package_can_request_independent_terms() {
        let data = json!({"steam_appid":42,"price_overview":{"currency":"USD"},
            "package_groups":[{"subs":[{"packageid":101,"price_in_cents_with_discount":1000},
                {"packageid":102},{"packageid":103,"price_in_cents_with_discount":1000},
                {"packageid":103,"price_in_cents_with_discount":1000}]}]});
        let options = project(data.clone(),"US");
        let get = |app,market,currency,language,pkg| options.package_query(app,market,currency,language,pkg);
        let key = get(42,"us","USD","english",101).unwrap();
        assert_eq!(key.package_id(),101);
        for (app,market,currency,language,pkg) in [(43,"US","USD","english",101),
            (42,"DE","USD","english",101),(42,"US","EUR","english",101),
            (42,"US","USD","schinese",101),(42,"US","USD","english",102),
            (42,"US","USD","english",103)] {
            assert!(get(app,market,currency,language,pkg).is_none());
        }
        let mut changed=data; changed["package_groups"][0]["subs"][0]["price_in_cents_with_discount"]=json!(2000);
        assert_ne!(project(changed,"US").package_query(42,"US","USD","english",101).unwrap(),key);
    }

    #[test]
    fn w52_editions_keep_groups_and_each_explicit_price_in_provider_order() {
        let options = project(json!({
            "steam_appid":42,
            "price_overview":{"currency":"USD","final":9999},
            "packages":[900],
            "package_groups":[
                {"name":"editions","title":"Editions","subs":[
                    {"packageid":101,"option_text":"<b>Standard</b>","price_in_cents_with_discount":"1200"},
                    {"packageid":102,"option_text":"Deluxe","price_in_cents_with_discount":2500}
                ]},
                {"title":"Extras","subs":[
                    {"packageid":103,"option_text":"Preview","price_in_cents_with_discount":0},
                    {"packageid":104,"option_text":"Different currency","price_in_cents_with_discount":2000,"currency":"EUR"},
                    {"packageid":105,"option_text":"Caption $8.00"}
                ]}
            ]
        }), "us");
        let groups = options.for_current(42, "US", "usd").unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].key.as_deref(), Some("editions"));
        assert_eq!(groups[0].title.as_deref(), Some("Editions"));
        assert_eq!(groups[1].key, None);
        assert_eq!(
            groups.iter().flat_map(|g| &g.packages).map(|p| (
                p.package_id,
                p.price.as_ref().map(|v| (v.final_in_minor_units, v.currency.as_str()))
            )).collect::<Vec<_>>(),
            [(101, Some((1200, "USD"))), (102, Some((2500, "USD"))),
             (103, Some((0, "USD"))), (104, None), (105, None)]
        );
        assert_eq!(groups[0].packages[0].name.as_deref(), Some("Standard"));
    }

    #[test]
    fn w52_editions_reject_cross_app_market_currency_or_missing_proof() {
        let base = json!({
            "steam_appid":"42",
            "price_overview":{"currency":"USD"},
            "package_groups":[{"subs":[{"packageid":101,"option_text":"Standard","price_in_cents_with_discount":600}]}]
        });
        let us = project(base.clone(), "US");
        let mut eu_payload = base.clone();
        eu_payload["price_overview"]["currency"] = json!("EUR");
        let de = project(eu_payload, "DE");
        assert!(us.for_current(42,"us","USD").is_some());
        assert!(de.for_current(42,"DE","EUR").is_some());
        for (options, id, country, currency) in [
            (&us, 42, "DE", "USD"), (&us, 42, "US", "EUR"),
            (&de, 42, "US", "EUR"), (&de, 42, "DE", "USD"),
            (&de, 99, "DE", "EUR"), (&de, 42, "DE", ""),
            (&de, 0, "DE", "EUR"),
        ] {
            assert!(options.for_current(id, country, currency).is_none());
        }
        let mut wrong_app = base.clone();
        wrong_app["steam_appid"] = json!(431);
        assert!(project(wrong_app, "US").for_current(42,"US","USD").is_none());
        let mut no_currency = base.clone();
        no_currency["price_overview"] = json!({});
        assert!(project(no_currency, "US").for_current(42,"US","USD").is_none());
        assert!(project(base, "").for_current(42,"US","USD").is_none());
    }

    #[test]
    fn m24t_edition_source_keeps_app_promos_and_duplicate_package_quotes_out() {
        // Exact App match and coincident final amount are intentionally not
        // evidence of the app promo applying to any package row.
        let data = json!({
            "steam_appid":42,
            "price_overview":{"currency":"USD","initial":2999,"final":1199,
                "discount_percent":60,"final_formatted":"$11.99"},
            "packages":[11,12,13,14,15,16,17],"dlc":[99,100],
            "package_groups":[{"name":"default","subs":[
                {"packageid":11,"option_text":"Deluxe - Expansion","price_in_cents_with_discount":1199},
                {"packageid":12,"option_text":"Pack claims 60% off but no quote"},
                {"packageid":13,"price_in_cents_with_discount":1199},
                {"packageid":14,"price_in_cents_with_discount":1199,"currency":"EUR"},
                {"packageid":15,"price_in_cents_with_discount":"+1199"},
                {"packageid":16,"price_in_cents_with_discount":1800,"currency":"usd"},
                {"packageid":17,"price_in_cents_with_discount":0}
            ]},{"name":"other","subs":[
                {"packageid":13,"price_in_cents_with_discount":1199}
            ]}]
        });
        let us = project(data.clone(),"US");
        let groups = us.for_current(42,"US","USD").unwrap();
        let result = groups.iter().flat_map(|g| &g.packages).map(|p|
            (p.package_id, p.price.as_ref().and_then(|q| q.amount_for_currency("USD")))
        ).collect::<Vec<_>>();
        assert_eq!(result, [
            (11,Some(1199)), (12,None), (14,None), (15,None), (16,Some(1800)), (17,Some(0)),
        ]);
        assert_eq!(groups[0].packages[0].name.as_deref(), Some("Deluxe - Expansion"));
        assert!(us.for_current(42,"DE","USD").is_none());
        assert!(us.for_current(42,"US","EUR").is_none());

        let mut de = data;
        de["price_overview"]["currency"] = json!("EUR");
        let de = project(de,"DE");
        let rows = &de.for_current(42,"DE","EUR").unwrap()[0].packages;
        assert_eq!(rows[2].price.as_ref().unwrap().amount_for_currency("EUR"), Some(1199));
        assert!(rows[4].price.is_none()); // explicit USD on the same DE resource
    }

    #[test]
    fn w52_editions_do_not_invent_packages_default_group_names_or_amounts() {
        let options = project(json!({
            "is_free":true,
            "packages":[901],
            "price_overview":{"currency":"USD","final":0},
            "package_groups":[
                {"subs":[{"packageid":0},{"packageid":201,"option_text":"One"},{"packageid":202,"price_in_cents_with_discount":null},
                    {"packageid":203,"price_in_cents_with_discount":-1}, {"packageid":204,"price_in_cents_with_discount":"missing"},
                    {"packageid":205,"price_in_cents_with_discount":"0"}]},
                {"name":"portable","subs":[{"packageid":201,"option_text":"Two","price_in_cents_with_discount":500}]}
            ]
        }), "US");
        let rows = options.for_current(42,"US","USD").unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].key.is_none() && rows[0].title.is_none());
        let pkgs = &rows[0].packages;
        assert_eq!(pkgs.iter().map(|p| p.package_id).collect::<Vec<_>>(), [202,203,204,205]);
        assert!(pkgs[..3].iter().all(|p| p.price.is_none() && p.name.is_none()));
        assert_eq!(pkgs[3].price.as_ref().unwrap().final_in_minor_units, 0);

        let bare_ids = project(json!({"packages":[901],"price_overview":{"currency":"EUR","final":0}}), "DE");
        assert!(bare_ids.for_current(42,"DE","EUR").is_none());
    }
}
