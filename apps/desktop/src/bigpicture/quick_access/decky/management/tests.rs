use super::*;

#[test]
fn back_restores_parent_and_consumes_the_transition_once() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    let parent = qa_id("decky-manage");
    section.focus.current = Some(parent);
    section.scroll.pos = 123.;
    page.open(&mut section);
    assert!(page.is_open());
    assert_eq!(section.focus.current, Some(qa_id(BACK)));
    page.open(&mut section);
    assert!(page.back(&mut section));
    assert_eq!(section.focus.current, Some(parent));
    assert_eq!(section.scroll.pos, 123.);
    assert!(!page.is_open());
    assert!(!page.back(&mut section));
    let mut picker = None;
    assert!(page.sync_picker(&mut picker));
    assert!(!page.sync_picker(&mut picker));
}

fn job(writing: bool) -> (Pending, mpsc::Sender<Result<Reply, Failure>>) {
    let (tx, rx) = mpsc::channel();
    let task = tokio::spawn(std::future::pending::<()>());
    (Pending { task, rx, writing }, tx)
}

#[tokio::test]
async fn abandoning_a_write_never_enables_automatic_retry() {
    for close in [false, true] {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        let (job, sender) = job(true);
        page.pending = Some(job);
        if close {
            page.close();
        } else {
            page.blur();
        }
        assert!(page.pending.is_none());
        assert!(sender.send(Ok(Reply::Queued)).is_err());
        page.close();
        page.open(&mut section);
        assert_eq!(page.notice, Notice::Unknown);
        assert!(page.catalog.is_none());
        assert!(page.review.is_none());
    }
}

#[tokio::test]
async fn stale_replies_cannot_restore_a_previous_page() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    let (read, sender) = job(false);
    page.pending = Some(read);
    page.close();
    assert!(sender.send(Err(Failure::Timeout)).is_err());
    page.open(&mut section);
    let (write, sender) = job(true);
    page.pending = Some(write);
    drop(sender);
    assert!(page.collect());
    assert_eq!(page.notice, Notice::Unknown);
    assert!(!page.collect());
}

#[tokio::test]
async fn queued_reload_requires_manual_refresh_after_return() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    let (write, sender) = job(true);
    page.pending = Some(write);
    assert!(sender.send(Ok(Reply::Queued)).is_ok());
    assert!(page.collect());
    page.back(&mut section);
    page.open(&mut section);
    assert_eq!(page.notice, Notice::Queued);
    assert!(page.catalog.is_none() && page.pending.is_none());
}

#[tokio::test]
async fn failed_refresh_keeps_uncertain_change_across_reentry() {
    for notice in [Notice::Queued, Notice::Unknown] {
        for disconnect in [false, true] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            page.open(&mut section);
            page.notice = notice;
            let (read, sender) = job(false);
            page.pending = Some(read);
            if !disconnect {
                assert!(sender.send(Err(Failure::Timeout)).is_ok());
            }
            drop(sender);
            assert!(page.collect());
            assert_eq!(page.notice, notice);
            assert!(page.back(&mut section));
            page.open(&mut section);
            assert_eq!(page.notice, notice);
            assert!(page.pending.is_none() && page.catalog.is_none() && page.review.is_none());
        }
    }
}

#[tokio::test]
async fn interrupted_refresh_cannot_erase_an_uncertain_change() {
    for notice in [Notice::Queued, Notice::Unknown] {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.notice = notice;
        let (read, sender) = job(false);
        page.pending = Some(read);
        page.blur();
        assert!(sender.send(Err(Failure::Timeout)).is_err());
        assert_eq!(page.notice, notice);
        page.close();
        page.open(&mut section);
        assert_eq!(page.notice, notice);
        assert!(page.pending.is_none() && page.catalog.is_none() && page.review.is_none());
    }
}
