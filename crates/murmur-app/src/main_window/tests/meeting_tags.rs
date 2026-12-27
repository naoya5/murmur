//! Exercise real Rune presses over an isolated store. No device, audio or user history.
use super::*;

#[test]
fn recording_tags_edit_filter_and_remain_hidden_on_private_reopen() {
    use murmur_core::meetings::MeetingTag;
    use murmur_runtime::meetings::TagAction;
    for ja in [false, true] {
        let mut screen = meetings_screen("project-tag-flow", true, ja, (1200., 1120.));
        let id = seed_meeting(&screen, 2);
        let other = seed_meeting(&screen, 4);
        screen.press("nav-meetings");
        screen.press("meetings-row-0");
        screen.press("meetings-edit-tags");
        screen.press("meetings-tag-input");
        screen.rt.ime(Ime::Commit("試作 Alpha".into()));
        screen.settle();
        screen.press("meetings-add-tag");
        assert!(screen.text().contains("試作 Alpha"));
        let meetings = screen.services.meetings().unwrap().clone();
        let tag = MeetingTag::parse("試作 Alpha").unwrap();
        let tags = meetings.selected_recording_tags(&id, 0).unwrap().unwrap();
        assert_eq!(tags, vec![tag.clone()]);
        assert!(!meetings.markdown(&id, true).unwrap().contains(tag.as_str()));
        assert!(meetings.search(tag.as_str()).unwrap().is_empty());
        screen.press("meetings-tag-filter");
        screen.press("meetings-filter-tag-0");
        assert!(screen.has("meetings-row-0"));
        assert!(!screen.has("meetings-row-1"));
        screen.update(Main::open_private_meetings);
        assert!(!screen.text().contains(tag.as_str()));
        assert!(!screen.has("meetings-tag-filter"));
        screen.press("meeting-show-recordings");
        assert!(
            screen.has("meetings-row-1"),
            "shield dropped the old filter"
        );
        screen.press("meetings-row-1");
        assert!(
            meetings
                .selected_recording_tags(&other, 0)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert!(
            !meetings
                .change_recording_tag(
                    &id,
                    0,
                    meetings.content_epoch(),
                    &tags,
                    &tag,
                    TagAction::Remove
                )
                .unwrap()
        );
        screen.press("meetings-tag-filter");
        screen.press("meetings-filter-tag-0");
        screen.press("meetings-row-0");
        screen.press("meetings-edit-tags");
        let old_view = screen.rt.state.snapshot().unwrap().meetings.clone();
        let old_epoch = meetings.content_epoch();
        screen.press("meetings-remove-tag-0");
        assert!(
            meetings
                .selected_recording_tags(&id, 0)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        screen.update(|main| main.apply_meetings(old_view));
        assert!(!screen.text().contains(tag.as_str()));
        assert!(!screen.has("meetings-clear-tag"));
        assert!(
            screen.has("meetings-row-1"),
            "no orphan label after removing its last assignment"
        );
        assert!(
            !meetings
                .change_recording_tag(&id, 0, old_epoch, &[], &tag, TagAction::Add)
                .unwrap()
        );
        screen.press("meetings-tag-filter");
        assert!(!screen.has("meetings-filter-tag-0"));
        screen.press("meetings-tag-filter");
        screen.press("meetings-edit-tags");
        screen.press("meetings-tag-input");
        screen.rt.ime(Ime::Commit("試作 Alpha".into()));
        screen.settle();
        screen.press("meetings-add-tag");
        screen.press("meetings-tag-filter");
        screen.press("meetings-filter-tag-0");
        assert!(screen.has("meetings-clear-tag"));
        screen.press("meetings-delete");
        screen.press("sheet-confirm");
        assert!(
            !screen.text().contains(tag.as_str()),
            "deleting the last tagged recording drops its label"
        );
        assert!(!screen.has("meetings-clear-tag"));
        assert!(meetings.filter_recording_tag(&tag).unwrap().is_empty());
    }
}
