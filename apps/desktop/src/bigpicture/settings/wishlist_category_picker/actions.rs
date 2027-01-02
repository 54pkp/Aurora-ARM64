//! Visit-local presentation continuity. No label, owner authority or command is stored here.
use super::{Choice, RowModel};

/// Keep the last positively read model across transient loading/empty/unavailable
/// paints, without treating it as current data or a write witness.
#[derive(Default)]
pub(super) struct ReadbackMemory {
    last: Option<(u64, Vec<RowModel>)>,
    selected: Option<Choice>,
    live: bool,
}

impl ReadbackMemory {
    pub(super) fn changed(&self, version: u64, rows: &[RowModel]) -> bool {
        !self.live || self.last.as_ref().is_none_or(|(old_version, old)| *old_version != version || old != rows)
    }
    pub(super) fn suspend(&mut self) { self.live = false; }
    /// Only return a real matching current row ID; no label or ordinal
    /// guessing after categories have been merged or reordered.
    pub(super) fn returning(&self, rows: &[RowModel]) -> Option<Choice> {
        if self.live { return None; }
        self.selected.filter(|choice| rows.iter().any(|row| row.choice == *choice))
    }
    /// A valid read-only Details opener is a new selection of the last
    /// current, already painted category. It cannot change the Ready model.
    pub(super) fn select_detail(&mut self, version:u64, rows:&[RowModel], choice:Choice) -> bool {
        if self.changed(version,rows) || !matches!(choice,Choice::Category(_))
            || !rows.iter().any(|row| row.choice==choice)
        { return false; }
        self.selected=Some(choice);
        true
    }

    /// Called only after the current nonempty Ready projection was actually
    /// painted. Neither a requested toggle nor a transient status can alter it.
    pub(super) fn record(&mut self, version: u64, rows: Vec<RowModel>, focused: Option<Choice>) {
        if rows.is_empty() {
            self.suspend();
            return;
        }
        self.selected = focused.filter(|choice| rows.iter().any(|row| row.choice == *choice));
        self.last = Some((version, rows));
        self.live = true;
    }
}

/// Do not arbitrarily award one of two simultaneous input owners.
pub(super) fn mixed_contact(pointer: bool, pad_edge: bool) -> bool { pointer && pad_edge }

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: u64, checked: bool, count: u32) -> RowModel {
        RowModel { choice: Choice::Category(id), checked, count }
    }

    #[test]
    fn m24t_empty_refresh_keeps_last_confirmed_only_and_rebinds_exact_id() {
        let a = row(7, true, 23);
        let b = row(9, false, 4);
        let mut memory = ReadbackMemory::default();
        memory.record(1, vec![a, b], Some(a.choice));
        assert!(!memory.changed(1, &[a,b]));
        memory.suspend();
        memory.record(2, vec![], None);
        assert!(memory.changed(1, &[a,b]));
        assert!(memory.returning(&[]).is_none());
        assert_eq!(memory.last.as_ref().unwrap().0, 1);
        assert_eq!(memory.last.as_ref().unwrap().1[0].count, 23);
        assert!(memory.last.as_ref().unwrap().1[0].checked);
        assert_eq!(memory.returning(&[b,a]), Some(a.choice));
        // Real merge removes 7; matching name/count/ordinal cannot be proof.
        assert_eq!(memory.returning(&[row(70,true,23), b]), None);
        let confirmed = row(7, false, 25);
        memory.record(3, vec![b, confirmed], Some(confirmed.choice));
        assert_eq!(memory.last.as_ref().unwrap().1[1].count, 25);
        assert!(!memory.last.as_ref().unwrap().1[1].checked);
        assert!(!memory.changed(3, &[b,confirmed]));
        assert!(memory.returning(&[confirmed,b]).is_none());
    }

    #[test]
    fn m46r_detail_selection_is_only_the_current_real_category() {
        let a=row(7,true,2);
        let b=row(9,false,3);
        let mut memory=ReadbackMemory::default();
        memory.record(1,vec![a,b],Some(a.choice));
        assert!(!memory.select_detail(2,&[a,b],b.choice));
        assert!(!memory.select_detail(1,&[b,a],b.choice));
        assert!(!memory.select_detail(1,&[a,b],Choice::Category(11)));
        assert!(!memory.select_detail(1,&[a,b],Choice::Refresh));
        assert!(memory.select_detail(1,&[a,b],b.choice));
        assert_eq!(memory.last.as_ref().unwrap().0,1);
        memory.suspend();
        assert!(!memory.select_detail(1,&[a,b],a.choice));
        assert_eq!(memory.returning(&[b,a]),Some(b.choice));
        assert!(memory.returning(&[a]).is_none());
    }

    #[test]
    fn m24t_simultaneous_inputs_require_neutral_rearm_not_two_writes() {
        assert!(mixed_contact(true,true));
        assert!(!mixed_contact(true,false));
        assert!(!mixed_contact(false,true));
        assert!(!mixed_contact(false,false));
    }

    #[test]
    fn m49b_confirmed_empty_refresh_does_not_restore_retired_category_after_repopulation() {
        // Production draw_ready appends a read-only Refresh row even when
        // project_values yields no categories. Unlike message/suspend this
        // is an actual painted selection in the current Ready view.
        let ready = |values| {
            let mut rows = super::super::project_values(values).unwrap();
            rows.push(RowModel { choice: Choice::Refresh, checked: false, count: 0 });
            rows
        };
        let mut memory = ReadbackMemory::default();
        let chosen = Choice::Category(9);
        let before = ready(vec![(7, 1, true), (9, 2, false), (11, 2, true)]);
        memory.record(1, before.clone(), Some(chosen));

        // A changed readback reorders the opt-in group and keeps the exact
        // ID while counts and check states change (names are not authority).
        let changed = ready(vec![(9, 3, true), (11, 2, true), (7, 1, false)]);
        assert!(memory.changed(2, &changed));
        assert!(!memory.select_detail(2, &changed, chosen));
        memory.suspend();
        assert_eq!(memory.returning(&changed), Some(chosen));
        memory.record(2, changed.clone(), Some(chosen));
        assert!(!memory.changed(2, &changed));

        // Unavailable is not a new readback. Confirmed empty, however,
        // paints only Refresh and must replace the old category focus.
        memory.suspend();
        assert_eq!(memory.returning(&changed), Some(chosen));
        let empty = ready(vec![]);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].choice, Choice::Refresh);
        assert_eq!(memory.returning(&empty), None);
        memory.record(3, empty, Some(Choice::Refresh));

        memory.suspend();
        let repopulated = ready(vec![(11, 2, true), (9, 3, true), (7, 1, false)]);
        assert_eq!(memory.returning(&repopulated), Some(Choice::Refresh));
        memory.record(4, repopulated.clone(), Some(Choice::Refresh));
        assert!(!memory.select_detail(3, &repopulated, chosen));
        assert!(!memory.select_detail(4, &repopulated, Choice::Refresh));
        assert!(memory.select_detail(4, &repopulated, chosen));

        // A replacement with the same checked count or position is not ID
        // evidence; even after returning from read-only detail, retire it.
        memory.suspend();
        let replacement = ready(vec![(11, 2, true), (99, 3, true), (7, 1, false)]);
        assert_eq!(memory.returning(&replacement), None);
        memory.record(5, replacement.clone(), None);
        memory.suspend();
        assert_eq!(memory.returning(&replacement), None);
    }

    #[test]
    fn m50p_old_request_cannot_restore_old_choice_after_new_check_projection() {
        let project = super::super::project_values;
        let old_rows = project(vec![(7, 1, true), (9, 3, false), (11, 3, false)]).unwrap();
        let new_rows = project(vec![(7, 1, true), (9, 3, true), (11, 3, false)]).unwrap();
        let a = Choice::Category(7);
        let b = Choice::Category(9);
        let mut memory = ReadbackMemory::default();
        memory.record(40, old_rows.clone(), Some(a));

        // A new Ready correlation can have identical projected rows (e.g.
        // rename-only reload, for which private labels aren't in RowModel).
        // The arriving paint is not a witness for a same-frame Details action.
        assert!(memory.changed(41, &old_rows), "identical rows must not hide a new request");
        assert!(!memory.select_detail(41, &old_rows, b));
        memory.record(41, old_rows.clone(), Some(a));
        assert!(memory.select_detail(41, &old_rows, b));
        assert!(!memory.select_detail(40, &old_rows, a));

        memory.suspend(); // a pending edit or recovering read isn't a new Ready
        assert_eq!(memory.returning(&new_rows), Some(b));
        assert!(super::super::confirmed_request(42, true, Some((42, true))));
        memory.record(42, new_rows.clone(), Some(b));

        // Even an otherwise current-looking late completion can't replace
        // the matching live request, and an old projection can't act on 42.
        assert!(!super::super::confirmed_request(41, true, Some((42, true))));
        assert!(!memory.select_detail(41, &new_rows, a));
        assert!(!memory.select_detail(42, &old_rows, a));
        assert!(!memory.changed(42, &new_rows));
        assert_eq!(memory.selected, Some(b));
        let (_, painted) = memory.last.as_ref().unwrap();
        assert_eq!(
            painted.iter().filter(|r| r.checked).map(|r| r.choice).collect::<Vec<_>>(),
            vec![a, b]
        );
    }

    #[test]
    fn m50p_retired_choice_is_not_restored_by_a_new_id_with_the_same_projection() {
        let project = super::super::project_values;
        let a = Choice::Category(7);
        let b = Choice::Category(9);
        let before = project(vec![(7, 1, true), (9, 3, true), (11, 3, false)]).unwrap();
        let successor = project(vec![(7, 1, true), (90, 3, true), (11, 3, false)]).unwrap();
        let mut memory = ReadbackMemory::default();
        memory.record(42, before.clone(), Some(a));
        assert!(memory.select_detail(42, &before, b));

        // A temporary status paint retains the last positive model but
        // supplies no Details witness. A positive read with 90 at 9's old
        // position still doesn't authorize 90 or bring 9 back.
        memory.suspend();
        memory.record(43, Vec::new(), None);
        assert_eq!(memory.last.as_ref().unwrap().0, 42);
        assert!(!memory.select_detail(42, &before, a));
        assert_eq!(memory.returning(&before), Some(b));
        assert_eq!(memory.returning(&successor), None, "removed identity has no fallback");
        memory.record(44, successor.clone(), None);
        assert!(!memory.select_detail(44, &successor, b));
        assert!(!memory.select_detail(42, &before, b));
        memory.suspend();
        assert_eq!(memory.returning(&before), None);
    }
}
