//! Minimal clean-room typed opt-out wire, from the local public settings client
//! field definitions. No credentials, address fields or per-app/clan contents
//! are modeled, decoded, retained or written.
use super::{EmailOption, EmailOptionsAvailability};
use prost::Message;

pub(super) const GET: &str = "UserAccount.GetOptOutEmailOptions#1";
pub(super) const SET: &str = "UserAccount.SetOptOutEmailOptions#1";
const MAX_WIRE: usize = 64 * 1024;

// The current-account request is empty. There is intentionally no token form.
#[derive(Clone, PartialEq, Message)]
pub(super) struct GetRequest {}

// Optional presence is significant. Same bool fields in GET and SET; no
// response-only self bit, address, token or scoped-list field in this type.
#[derive(Clone, PartialEq, Eq, Message)]
pub(super) struct Flags {
    #[prost(bool, optional, tag = "2")]
    all: Option<bool>,
    #[prost(bool, optional, tag = "3")]
    wishlist_sales: Option<bool>,
    #[prost(bool, optional, tag = "4")]
    seasonal_promo: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    wishlist_releases: Option<bool>,
    #[prost(bool, optional, tag = "6")]
    greenlight_releases: Option<bool>,
    #[prost(bool, optional, tag = "7")]
    curator_connect: Option<bool>,
    #[prost(bool, optional, tag = "8")]
    creator_home_releases: Option<bool>,
    #[prost(bool, optional, tag = "9")]
    in_library_events: Option<bool>,
    #[prost(bool, optional, tag = "12")]
    loyalty_awards_received: Option<bool>,
    #[prost(bool, optional, tag = "13")]
    partner_messages: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    year_in_review: Option<bool>,
    #[prost(bool, optional, tag = "15")]
    wishlist_demo_releases: Option<bool>,
    #[prost(bool, optional, tag = "16")]
    creator_home_demo_releases: Option<bool>,
    #[prost(bool, optional, tag = "17")]
    next_fest_starts: Option<bool>,
    #[prost(bool, optional, tag = "18")]
    theme_sale_starts: Option<bool>,
    #[prost(bool, optional, tag = "19")]
    season_pass_ship: Option<bool>,
    #[prost(bool, optional, tag = "20")]
    roadmap_ship: Option<bool>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Readback {
    flags: Flags,
    // Presence only, never the contents: without a proved preservation
    // contract, these responses may be observed but cannot authorize SET.
    scoped_records: bool,
    unknown_fields: bool,
}

impl Flags {
    fn complete(&self) -> bool {
        self.all.is_some()
            && self.wishlist_sales.is_some()
            && self.seasonal_promo.is_some()
            && self.wishlist_releases.is_some()
            && self.greenlight_releases.is_some()
            && self.curator_connect.is_some()
            && self.creator_home_releases.is_some()
            && self.in_library_events.is_some()
            && self.loyalty_awards_received.is_some()
            && self.partner_messages.is_some()
            && self.year_in_review.is_some()
            && self.wishlist_demo_releases.is_some()
            && self.creator_home_demo_releases.is_some()
            && self.next_fest_starts.is_some()
            && self.theme_sale_starts.is_some()
            && self.season_pass_ship.is_some()
            && self.roadmap_ship.is_some()
    }

    fn selected(&self, option: EmailOption) -> Option<bool> {
        match option {
            EmailOption::AllMarketing => self.all,
            EmailOption::WishlistSales => self.wishlist_sales,
            EmailOption::SeasonalPromo => self.seasonal_promo,
            EmailOption::WishlistReleases => self.wishlist_releases,
            EmailOption::CuratorConnect => self.curator_connect,
            EmailOption::CreatorHomeReleases => self.creator_home_releases,
            EmailOption::InLibraryEvents => self.in_library_events,
            EmailOption::LoyaltyAwardsReceived => self.loyalty_awards_received,
            EmailOption::PartnerMessages => self.partner_messages,
            EmailOption::YearInReview => self.year_in_review,
            EmailOption::WishlistDemoReleases => self.wishlist_demo_releases,
            EmailOption::CreatorHomeDemoReleases => self.creator_home_demo_releases,
            EmailOption::SeasonPassShip => self.season_pass_ship,
            EmailOption::RoadmapShip => self.roadmap_ship,
        }
    }

    fn assign(&mut self, option: EmailOption, value: bool) {
        match option {
            EmailOption::AllMarketing => self.all = Some(value),
            EmailOption::WishlistSales => self.wishlist_sales = Some(value),
            EmailOption::SeasonalPromo => self.seasonal_promo = Some(value),
            EmailOption::WishlistReleases => self.wishlist_releases = Some(value),
            EmailOption::CuratorConnect => self.curator_connect = Some(value),
            EmailOption::CreatorHomeReleases => self.creator_home_releases = Some(value),
            EmailOption::InLibraryEvents => self.in_library_events = Some(value),
            EmailOption::LoyaltyAwardsReceived => self.loyalty_awards_received = Some(value),
            EmailOption::PartnerMessages => self.partner_messages = Some(value),
            EmailOption::YearInReview => self.year_in_review = Some(value),
            EmailOption::WishlistDemoReleases => self.wishlist_demo_releases = Some(value),
            EmailOption::CreatorHomeDemoReleases => self.creator_home_demo_releases = Some(value),
            EmailOption::SeasonPassShip => self.season_pass_ship = Some(value),
            EmailOption::RoadmapShip => self.roadmap_ship = Some(value),
        }
    }
}

impl Readback {
    pub(super) fn opted_out(&self, option: EmailOption) -> Option<bool> {
        self.flags.selected(option)
    }

    pub(super) fn availability(&self) -> EmailOptionsAvailability {
        if self.scoped_records || self.unknown_fields { EmailOptionsAvailability::AdditionalOptionsUnverified }
        else if !self.flags.complete() { EmailOptionsAvailability::Incomplete }
        else { EmailOptionsAvailability::Writable }
    }

    pub(super) fn writable(&self) -> bool { self.availability() == EmailOptionsAvailability::Writable }

    pub(super) fn change(&self, option: EmailOption, opted_out: bool) -> Option<Flags> {
        // The official global switch suppresses individual email selection.
        if !self.writable() || self.opted_out(option)? == opted_out
            || (option != EmailOption::AllMarketing && self.flags.all != Some(false)) {
            return None;
        }
        let mut desired = self.flags.clone();
        desired.assign(option, opted_out);
        Some(desired)
    }

    pub(super) fn confirms(&self, expected: &Flags) -> bool {
        self.writable() && &self.flags == expected
    }
}

fn varint(input: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..=63).step_by(7) {
        let (&byte, rest) = (*input).split_first()?;
        *input = rest;
        if shift == 63 && byte > 1 { return None; }
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 { return Some(value); }
    }
    None
}

fn skip(input: &mut &[u8], len: usize) -> Option<()> {
    *input = (*input).get(len..)?;
    Some(())
}

fn skip_field(input: &mut &[u8], wire: u64) -> Option<()> {
    match wire {
        0 => { varint(input)?; Some(()) },
        1 => skip(input, 8),
        2 => { let len = usize::try_from(varint(input)?).ok()?; skip(input, len) },
        5 => skip(input, 4),
        // Groups, malformed wire types, and truncations are not trustworthy.
        _ => None,
    }
}

pub(super) fn decode(body: &[u8]) -> Option<Readback> {
    if body.len() > MAX_WIRE { return None; }
    let mut input = body;
    let mut seen = 0u32;
    let mut is_self = false;
    let mut scoped_records = false;
    let mut unknown_fields = false;
    while !input.is_empty() {
        let key = varint(&mut input)?;
        let tag = key >> 3;
        let wire = key & 7;
        if tag == 0 || tag > 0x1fff_ffff { return None; }
        match tag {
            2..=9 | 12..=21 => {
                if wire != 0 { return None; }
                let bit = 1u32 << tag;
                if seen & bit != 0 { return None; }
                seen |= bit;
                let value = varint(&mut input)?;
                if value > 1 { return None; }
                if tag == 21 { is_self = value == 1; }
            }
            1 => {
                // Skip the optional address by length only. Never decode it.
                if wire != 2 || seen & 2 != 0 { return None; }
                seen |= 2;
                skip_field(&mut input, wire)?;
            }
            10 | 11 => {
                // Neither inspect nor retain even a single scoped record.
                if wire != 2 { return None; }
                scoped_records = true;
                skip_field(&mut input, wire)?;
            }
            _ => {
                unknown_fields = true;
                skip_field(&mut input, wire)?;
            }
        }
    }
    if !is_self { return None; }
    // prost skips unknown fields; only the bool-only Flags type is decoded.
    let flags = Flags::decode(body).ok()?;
    Some(Readback { flags, scoped_records, unknown_fields })
}

// The official SET response is an empty message, not a preferences snapshot.
pub(super) fn empty_ack(body: &[u8]) -> bool { body.is_empty() }

#[cfg(test)]
pub(super) fn fixture() -> Readback {
    let mut bytes = Flags {
        all: Some(false),
        wishlist_sales: Some(false),
        seasonal_promo: Some(false),
        wishlist_releases: Some(true),
        greenlight_releases: Some(false),
        curator_connect: Some(false),
        creator_home_releases: Some(true),
        in_library_events: Some(false),
        loyalty_awards_received: Some(false),
        partner_messages: Some(true),
        year_in_review: Some(false),
        wishlist_demo_releases: Some(false),
        creator_home_demo_releases: Some(true),
        next_fest_starts: Some(false),
        theme_sale_starts: Some(false),
        season_pass_ship: Some(true),
        roadmap_ship: Some(false),
    }.encode_to_vec();
    bytes.extend_from_slice(&[0xa8, 1, 1]); // is_self=true, tag 21
    decode(&bytes).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_email_wire_presence_self_and_unknown_fail_closed() {
        assert!(decode(&[]).is_none());
        assert!(decode(&[0xa8,1,0]).is_none());
        assert!(decode(&[0xa8,1,1,0xa8,1,1]).is_none());
        assert!(decode(&[0xa8,1,2]).is_none());
        assert!(decode(&[0x10,2,0xa8,1,1]).is_none());
        assert!(decode(&[0x10,0,0x10,1,0xa8,1,1]).is_none());
        let sparse = decode(&[0x10,0,0xa8,1,1]).unwrap();
        assert_eq!(sparse.opted_out(EmailOption::AllMarketing),Some(false));
        assert_eq!(sparse.opted_out(EmailOption::WishlistSales),None);
        assert!(!sparse.writable());
        assert_eq!(sparse.availability(),EmailOptionsAvailability::Incomplete);
        // A different service's notification mask is not a valid self response.
        assert!(decode(&[0x0a,4,8,1,16,4]).is_none());
        let complete=fixture();
        let mut body=complete.flags.encode_to_vec();
        body.extend_from_slice(&[0xa8,1,1]);
        assert!(decode(&body).unwrap().writable());
        let mut scoped=body.clone();
        scoped.extend_from_slice(&[0x52,2,0,0]); // opaque synthetic record
        assert!(!decode(&scoped).unwrap().writable());
        assert_eq!(decode(&scoped).unwrap().availability(),EmailOptionsAvailability::AdditionalOptionsUnverified);
        let mut unknown=body.clone();
        unknown.extend_from_slice(&[0xb0,1,0]); // future optional field
        assert!(!decode(&unknown).unwrap().writable());
        assert_eq!(decode(&unknown).unwrap().availability(),EmailOptionsAvailability::AdditionalOptionsUnverified);
        let mut opaque=body.clone();
        opaque.extend_from_slice(&[0x0a,2,0xff,0xff]); // opaque bytes, never UTF8 decode
        assert!(decode(&opaque).unwrap().writable());
        opaque.push(0x0a); // malformed duplicate/length
        assert!(decode(&opaque).is_none());
        assert!(empty_ack(&[]));
        assert!(!empty_ack(&[0x10,0]));
    }

    #[test]
    fn w52_email_wire_preserves_every_unselected_flag_and_global_semantics() {
        let current=fixture();
        let desired=current.change(EmailOption::WishlistSales,true).unwrap();
        let mut expected=current.flags.clone();
        expected.wishlist_sales=Some(true);
        assert_eq!(desired,expected);
        assert!(!current.confirms(&desired));
        let bytes=desired.encode_to_vec();
        let mut response=bytes.clone();
        response.extend_from_slice(&[0xa8,1,1]);
        let actual=decode(&response).unwrap();
        assert!(actual.confirms(&desired));
        // No token, scope lists or self bit in outgoing SET.
        assert!(decode(&bytes).is_none());
        let global=current.change(EmailOption::AllMarketing,true).unwrap();
        let mut expected=current.flags.clone();
        expected.all=Some(true);
        assert_eq!(global,expected);
        let mut response=global.encode_to_vec();
        response.extend_from_slice(&[0xa8,1,1]);
        let disabled=decode(&response).unwrap();
        assert!(disabled.change(EmailOption::WishlistSales,true).is_none());
        assert!(disabled.change(EmailOption::AllMarketing,false).is_some());
        assert!(current.change(EmailOption::WishlistSales,false).is_none());
        let mut altered=desired.clone();
        altered.partner_messages=Some(!altered.partner_messages.unwrap());
        let mut response=altered.encode_to_vec();
        response.extend_from_slice(&[0xa8,1,1]);
        assert!(!decode(&response).unwrap().confirms(&desired));
    }

    #[test]
    fn m48o_email_two_confirmed_categories_preserve_all_other_wire_values() {
        // Exercise both sequential orders. Each action has its own independent
        // self readback; a SET body or empty acknowledgement is not a read.
        for pair in [
            [(EmailOption::WishlistSales, true), (EmailOption::PartnerMessages, false)],
            [(EmailOption::PartnerMessages, false), (EmailOption::WishlistSales, true)],
        ] {
            let mut expected = fixture().flags;
            // Known to the wire, not exposed as editable categories. Non-default
            // values must survive both complete outbound SET payloads.
            expected.greenlight_releases = Some(true);
            expected.next_fest_starts = Some(true);
            expected.theme_sale_starts = Some(true);
            let self_read = |flags: &Flags| {
                let mut bytes = flags.encode_to_vec();
                bytes.extend_from_slice(&[0xa8, 1, 1]);
                decode(&bytes).unwrap()
            };
            let initial = self_read(&expected);
            let mut current = initial.clone();
            for (option, value) in pair {
                let desired = current.change(option, value).unwrap();
                match option {
                    EmailOption::WishlistSales => expected.wishlist_sales = Some(value),
                    EmailOption::PartnerMessages => expected.partner_messages = Some(value),
                    _ => unreachable!(),
                }
                let sent = desired.encode_to_vec();
                assert_eq!(Flags::decode(&sent[..]).unwrap(), expected);
                assert!(decode(&sent).is_none(), "SET state is not self GET evidence");
                assert!(!current.confirms(&desired), "previous snapshot cannot confirm change");
                assert!(!initial.confirms(&desired), "initial snapshot cannot confirm either action");
                current = self_read(&expected);
                assert!(current.confirms(&desired));
                assert!(current.change(option, value).is_none(), "same-value retry is not a change");
            }
            assert_eq!(current.opted_out(EmailOption::WishlistSales), Some(true));
            assert_eq!(current.opted_out(EmailOption::PartnerMessages), Some(false));
        }
    }

    #[test]
    fn m48o_email_partial_and_unknown_postreads_never_authorize_another_change() {
        let starting = fixture();
        let desired = starting.change(EmailOption::WishlistSales, true).unwrap();
        assert!(empty_ack(&[]));
        assert!(decode(&[]).is_none(), "empty SET ack is not a preference snapshot");
        for (missing_partner, extras, availability) in [
            (true, &[][..], EmailOptionsAvailability::Incomplete),
            (false, &[0xb0, 1, 0][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
            (true, &[0xb0, 1, 0][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
            (false, &[0x5a, 0][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
            (true, &[0x52, 0, 0xb0, 1, 0][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
        ] {
            let mut returned = desired.clone();
            if missing_partner {
                returned.partner_messages = None;
            }
            let mut bytes = returned.encode_to_vec();
            bytes.extend_from_slice(extras);
            bytes.extend_from_slice(&[0xa8, 1, 1]);
            let observed = decode(&bytes).unwrap();
            assert_eq!(observed.opted_out(EmailOption::WishlistSales), Some(true));
            assert_eq!(observed.opted_out(EmailOption::PartnerMessages),
                if missing_partner { None } else { Some(true) });
            assert!(!observed.writable());
            assert!(!observed.confirms(&desired));
            assert_eq!(observed.availability(), availability);
            assert!(observed.change(EmailOption::SeasonalPromo, true).is_none());
            assert!(observed.change(EmailOption::AllMarketing, true).is_none());
            // Check the identical optional-field encoding used for a fresh
            // complete second action, not merely the in-memory flag values.
            let fresh = {
                let mut full = desired.encode_to_vec();
                full.extend_from_slice(&[0xa8, 1, 1]);
                decode(&full).unwrap()
            };
            let next = fresh.change(EmailOption::PartnerMessages, false).unwrap();
            assert_eq!(Flags::decode(&next.encode_to_vec()[..]).unwrap().partner_messages, Some(false));
        }
    }

    #[test]
    fn m48o_email_matching_selected_rows_do_not_confirm_hidden_flag_drift() {
        let current = fixture();
        let desired = current.change(EmailOption::WishlistSales, true).unwrap();
        for omit_hidden_field in [false, true] {
            let mut reply = desired.clone();
            reply.next_fest_starts = if omit_hidden_field { None } else { Some(true) };
            let mut bytes = reply.encode_to_vec();
            bytes.extend_from_slice(&[0xa8, 1, 1]);
            let observed = decode(&bytes).unwrap();
            assert_eq!(observed.opted_out(EmailOption::WishlistSales), Some(true));
            assert_eq!(observed.opted_out(EmailOption::PartnerMessages), Some(true));
            assert_eq!(observed.writable(), !omit_hidden_field);
            assert!(!observed.confirms(&desired), "hidden-field change is not an exact readback");
        }
    }

    // Build independent GET fixtures by reordering whole protobuf fields,
    // including the self witness. Never compare response bytes to SET bytes.
    fn m54w_self_read(flags: &Flags, omit: Option<u64>, extra: &[u8], order: usize) -> Readback {
        let encoded = flags.encode_to_vec();
        let mut cursor = encoded.as_slice();
        let mut fields = vec![&[0xa8, 1, 1][..], &[0x0a, 2, 0xff, 0xfe][..]];
        while !cursor.is_empty() {
            let start = cursor;
            let key = varint(&mut cursor).unwrap();
            assert_eq!(key & 7, 0);
            varint(&mut cursor).unwrap();
            if Some(key >> 3) != omit {
                fields.push(&start[..start.len() - cursor.len()]);
            }
        }
        fields.insert(order % (fields.len() + 1), extra);
        let rotation = order % fields.len();
        fields.rotate_right(rotation);
        if order % 2 == 0 {
            fields.reverse();
        }
        decode(&fields.concat()).expect("well-formed synthetic self GET")
    }

    #[test]
    fn m54w_email_same_family_reordered_reads_keep_unselected_flags() {
        use EmailOption::{WishlistDemoReleases, WishlistReleases, WishlistSales};
        let now = std::time::Instant::now();
        let baseline = fixture();
        // Three distinct options in the same family, including one opt-in.
        let actions = [(WishlistSales, true), (WishlistReleases, false), (WishlistDemoReleases, true)];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut expected = baseline.flags.clone();
            expected.next_fest_starts = Some(true);
            expected.theme_sale_starts = Some(true);
            let mut offered = m54w_self_read(&expected, None, &[], 0);
            for (i, index) in order.into_iter().enumerate() {
                let (option, value) = actions[index];
                let preflight = m54w_self_read(&expected, None, &[], 2 * i + 1);
                let Some(sent) = super::super::match_preflight(&offered, &preflight, now, now, option, value)
                else { panic!("complete reordered pre-read rejected on step {i}") };
                match option {
                    WishlistSales => expected.wishlist_sales = Some(true),
                    WishlistReleases => expected.wishlist_releases = Some(false),
                    WishlistDemoReleases => expected.wishlist_demo_releases = Some(true),
                    _ => unreachable!(),
                }
                assert_eq!(Flags::decode(sent.encode_to_vec().as_slice()).unwrap(), expected);
                assert!(!offered.confirms(&sent), "an older snapshot cannot confirm this change");
                offered = m54w_self_read(&expected, None, &[], 2 * i + 2);
                assert!(offered.confirms(&sent), "field order must not affect confirmation");
            }
        }
    }

    #[test]
    fn m54w_email_incomplete_or_future_same_family_read_requires_new_verification() {
        use EmailOption::{WishlistDemoReleases, WishlistReleases, WishlistSales};
        let now = std::time::Instant::now();
        let baseline = fixture();
        let first = baseline.change(WishlistSales, true).unwrap();
        let match_demo = |before: &Readback, current: &Readback| -> Option<Flags> {
            super::super::match_preflight(before, current, now, now, WishlistDemoReleases, true)
        };
        // Before applying another wishlist option, an omitted
        // releases value must never be mistaken for explicit false.
        let cases = [
            (Some(5), &[][..], EmailOptionsAvailability::Incomplete),
            (None, &[0xb2, 1, 2, 0xff, 0xfe][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
            (Some(5), &[0xb2, 1, 2, 0xff, 0xfe][..], EmailOptionsAvailability::AdditionalOptionsUnverified),
        ];
        let clean = m54w_self_read(&first, None, &[], 9);
        for (omitted, extra, availability) in cases {
            for order in [0, 1, 9, 19] {
                let suspect = m54w_self_read(&first, omitted, extra, order);
                assert_eq!(suspect.opted_out(WishlistSales), Some(true));
                assert_eq!(suspect.opted_out(WishlistReleases), if omitted.is_some() { None } else { Some(true) });
                assert_eq!(suspect.availability(), availability);
                assert!(!suspect.confirms(&first));
                assert!(match_demo(&clean, &suspect).is_none(), "bad independent pre-read");
                assert!(match_demo(&suspect, &clean).is_none(), "unverified offered snapshot");
                assert!(match_demo(&suspect, &suspect).is_none(), "matching bad snapshots");
                assert!(match_demo(&baseline, &clean).is_none(), "pre-action snapshot is stale");
                let next = match_demo(&clean, &m54w_self_read(&first, None, &[], order)).unwrap();
                let mut expected = first.clone();
                expected.wishlist_demo_releases = Some(true);
                assert_eq!(Flags::decode(next.encode_to_vec().as_slice()).unwrap(), expected);
                assert!(m54w_self_read(&expected, None, &[], order + 1).confirms(&next));
            }
        }
    }

    // The wire has more flags than selectable categories. Every singular
    // bool, including the non-editable flags and self evidence, must reject
    // repeated encoding and non-Boolean values rather than prost last-wins.
    #[test]
    fn m50q_email_all_singular_flags_reject_duplicate_and_non_boolean() {
        let original = fixture();
        let desired = original.change(EmailOption::WishlistSales, true).unwrap();
        let mut complete = desired.encode_to_vec();
        complete.extend_from_slice(&[0xa8, 1, 1]);
        assert!(decode(&complete).unwrap().confirms(&desired));
        // Enumerate actual protobuf varints without relying on Flags::decode
        // (which would otherwise collapse duplicates before our guard).
        let mut cursor = complete.as_slice();
        let mut count = 0;
        let mut tags = Vec::new();
        while !cursor.is_empty() {
            let start = cursor;
            let key = varint(&mut cursor).unwrap();
            assert_eq!(key & 7, 0);
            let value = varint(&mut cursor).unwrap();
            assert!(value <= 1);
            let consumed = start.len() - cursor.len();
            let tag = key >> 3;
            tags.push(tag);
            let key_len = consumed - 1;
            for duplicate_value in [value as u8, 1 - value as u8, 2, 127] {
                let mut duplicated = complete.clone();
                duplicated.extend_from_slice(&start[..key_len]);
                duplicated.push(duplicate_value);
                assert!(decode(&duplicated).is_none(), "accepted trailing tag {tag} value {duplicate_value}");
                // A duplicate placed before the original is no safer.
                let mut before = start[..key_len].to_vec();
                before.push(duplicate_value);
                before.extend_from_slice(&complete);
                assert!(decode(&before).is_none(), "accepted leading tag {tag} value {duplicate_value}");
            }
            // No existing copy: replace the one value with an unknown enum.
            for bad in [2, 127] {
                let mut invalid = complete.clone();
                let pos = complete.len() - start.len() + key_len;
                invalid[pos] = bad;
                assert!(decode(&invalid).is_none(), "accepted non-bool tag {tag}");
            }
            count += 1;
        }
        tags.sort_unstable();
        assert_eq!(tags, [2,3,4,5,6,7,8,9,12,13,14,15,16,17,18,19,20,21]);
        assert_eq!(count, 18);
        assert_eq!(original.opted_out(EmailOption::WishlistSales), Some(false));
        assert_eq!(original.opted_out(EmailOption::PartnerMessages), Some(true));
    }

    #[test]
    fn m50q_email_unknown_wire_shapes_and_truncations_cannot_confirm_or_retry() {
        let original = fixture();
        let desired = original.change(EmailOption::WishlistSales, true).unwrap();
        let mut full = desired.encode_to_vec();
        full.extend_from_slice(&[0xa8, 1, 1]);
        assert!(decode(&full).unwrap().confirms(&desired));
        // Unknown future tag 22, using each supported opaque payload shape.
        for extra in [
            &[0xb0, 1, 127][..],
            &[0xb1, 1, 0,0,0,0,0,0,0,0][..],
            &[0xb2, 1, 3, 0xff,0xff,0xff][..],
            &[0xb5, 1, 0,0,0,0][..],
        ] {
            let mut extended = full.clone();
            extended.extend_from_slice(extra);
            let observed = decode(&extended).expect("well-formed unknown field is readable, not writable");
            assert_eq!(observed.opted_out(EmailOption::WishlistSales), Some(true));
            assert_eq!(observed.opted_out(EmailOption::PartnerMessages), Some(true));
            assert_eq!(observed.availability(), EmailOptionsAvailability::AdditionalOptionsUnverified);
            assert!(!observed.confirms(&desired));
            assert!(observed.change(EmailOption::WishlistSales, false).is_none());
            assert!(observed.change(EmailOption::PartnerMessages, false).is_none());
            // For each payload prefix, a key or value ending mid-field is invalid.
            for n in 1..extra.len() {
                let mut partial = full.clone();
                partial.extend_from_slice(&extra[..n]);
                assert!(decode(&partial).is_none(), "partial extra {extra:?}, {n}");
            }
        }
        for bad in [
            &[0][..], // zero key
            &[0xb3, 1][..], // unsupported group
            &[0xb6, 1][..], // invalid wire
            &[0xb0, 1, 0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,2][..], // varint overflow
            &[0xb2, 1, 0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,1][..], // unrepresentable remaining length
            &[0x0a, 0, 0x0a, 0][..], // duplicate opaque address (no content)
        ] {
            let mut invalid = full.clone();
            invalid.extend_from_slice(bad);
            assert!(decode(&invalid).is_none(), "malformed payload accepted {bad:?}");
        }
        // Retry is explicitly a new complete self GET, not reuse of an
        // anomalous response or the outbound SET state / ack.
        assert!(decode(&desired.encode_to_vec()).is_none());
        assert!(!empty_ack(&full));
        let fresh = decode(&full).unwrap();
        let next = fresh.change(EmailOption::PartnerMessages, false).unwrap();
        let mut expected = desired;
        expected.partner_messages = Some(false);
        assert_eq!(next, expected);
        assert_eq!(original.opted_out(EmailOption::WishlistSales), Some(false));
        assert_eq!(original.opted_out(EmailOption::PartnerMessages), Some(true));
    }

    #[test]
    fn m50q_email_incomplete_hidden_presence_and_payload_bound_fail_closed() {
        let original = fixture();
        let desired = original.change(EmailOption::WishlistSales, true).unwrap();
        // These three flags are known to the wire but not exposed in the UI.
        for missing in [6_u64, 17, 18] {
            let mut body = desired.encode_to_vec();
            body.extend_from_slice(&[0xa8, 1, 1]);
            let mut cursor = body.as_slice();
            let mut reduced = Vec::new();
            while !cursor.is_empty() {
                let start = cursor;
                let key = varint(&mut cursor).unwrap();
                varint(&mut cursor).unwrap();
                if key >> 3 != missing {
                    reduced.extend_from_slice(&start[..start.len()-cursor.len()]);
                }
            }
            let observed = decode(&reduced).unwrap();
            assert_eq!(observed.availability(), EmailOptionsAvailability::Incomplete);
            assert_eq!(observed.opted_out(EmailOption::WishlistSales), Some(true));
            assert_eq!(observed.opted_out(EmailOption::PartnerMessages), Some(true));
            assert!(!observed.confirms(&desired));
            assert!(observed.change(EmailOption::AllMarketing, true).is_none());
            assert!(observed.change(EmailOption::PartnerMessages, false).is_none());
        }

        // A synthetic opaque future record occupying the maximum allowed
        // message should parse as unverified (not as a writable snapshot).
        let mut full = desired.encode_to_vec();
        full.extend_from_slice(&[0xa8,1,1]);
        let len = MAX_WIRE - full.len() - 5; // two-byte tag, three-byte length
        assert!((16384..2097152).contains(&len));
        full.extend_from_slice(&[0xb2,1, (len as u8 & 0x7f) | 0x80, ((len >> 7) as u8 & 0x7f) | 0x80, (len >> 14) as u8]);
        full.resize(MAX_WIRE, 0);
        let bounded = decode(&full).unwrap();
        assert_eq!(bounded.availability(), EmailOptionsAvailability::AdditionalOptionsUnverified);
        assert!(!bounded.confirms(&desired));
        // Insert a complete, well-formed unknown varint before the opaque
        // record; only the message-size guard should reject this shape.
        full.splice(0..0, [0xb0,1,0]);
        assert_eq!(full.len(), MAX_WIRE + 3);
        assert!(decode(&full).is_none());
    }
}
