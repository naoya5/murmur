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
        // Pressing the filter previously rendered real private text. On a shielded
        // reopening it must disappear in the very first frame, not after a fade.
        assert!(screen.text().contains(tag.as_str()));
        for suggestion in [false, true] {
            screen.update_tx(|main, tx| {
                tx.animated(); // simulate reopening while a transition is active
                if suggestion {
                    let mut settings = main.settings().clone();
                    settings.meeting_app_suggestions = true;
                    main.apply_published_settings(&settings);
                    main.open_meeting_suggestion(tx);
                } else {
                    main.open_private_meetings(tx);
                }
            });
            assert!(screen.rt.state.meeting_records_hidden);
            assert!(!screen.text().contains(tag.as_str()));
            assert!(!screen.text().contains("the local side"));
            assert!(!screen.rt.elements().iter().any(|el| {
                el.label
                    .as_ref()
                    .is_some_and(|label| label.contains(tag.as_str()))
            }));
            assert!(!screen.has("meetings-tag-filter"));
            if !suggestion {
                screen.press("meeting-show-recordings");
                screen.press("meetings-tag-filter");
                screen.press("meetings-filter-tag-0");
                assert!(screen.text().contains(tag.as_str()));
            }
        }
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
