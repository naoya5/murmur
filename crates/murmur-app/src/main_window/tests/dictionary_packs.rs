//! Drive the dictionary screen, both picker callbacks and the actual scratch settings writer.
use super::*;
use murmur_core::dictionary_pack as pack;
use murmur_runtime::adapters::dictionary_pack as files;

fn entry(id: &str, word: &str, scope: DictionaryScope) -> DictionaryEntry {
    DictionaryEntry {
        id: id.into(),
        written: word.into(),
        readings: vec![],
        scope,
    }
}

#[test]
fn review_cancel_apply_undo_and_export_are_explicit_in_both_languages() {
    for (lang, ui) in [(UiLanguage::Ja, &i18n::JA), (UiLanguage::En, &i18n::EN)] {
        let old = entry("local-private-id", "既存", DictionaryScope::Ja);
        let mut s = Screen::sized(
            "pack-ui",
            Settings {
                ui_language: lang,
                onboarding_completed: true,
                dictionary: vec![old.clone()],
                ..Settings::default()
            },
            &[],
            (1100., 900.),
        );
        let words = ui.dictionary;
        let source = s._scratch.path().join("source.murmurwords");
        let destination = s._scratch.path().join("copy.murmurwords");
        let mut clash = entry("not-imported", "different", DictionaryScope::Both);
        clash.readings.push("既存".into());
        let a = entry("not-imported", "one", DictionaryScope::En);
        let b = entry("not-imported", "二", DictionaryScope::Ja);
        files::export(&source, &[old.clone(), clash, a, b]).unwrap();
        s.press("nav-dictionary");
        assert!(!s.has("pack-import"));
        s.press("pack-open");
        s.press("pack-import");
        assert_eq!(s.rt.file_dialog().unwrap().0, rune::FileDialogKind::Open);
        s.rt.resolve_file_dialog(None).unwrap();
        s.settle();
        assert!(!s.has("pack-apply"));
        for cancel in [true, false] {
            s.press("pack-import");
            s.rt.resolve_file_dialog(Some(source.clone())).unwrap();
            s.settle();
            assert!(s.text().contains(words.pack_skip));
            assert!(
                s.text()
                    .contains(&format!("{}: 2 / 1 / 1", words.pack_review))
            );
            assert!(s.services.settings().dictionary.as_slice() == std::slice::from_ref(&old));
            s.press(if cancel { "pack-cancel" } else { "pack-apply" });
        }
        let saved = s.services.settings().dictionary.clone();
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[0].id, old.id);
        assert_ne!(saved[1].id, saved[2].id);
        assert_ne!(saved[1].id, "not-imported");
        s.press("pack-export");
        assert_eq!(s.rt.file_dialog().unwrap().0, rune::FileDialogKind::Save);
        s.rt.resolve_file_dialog(Some(destination.clone())).unwrap();
        s.settle();
        let bytes = std::fs::read(&destination).unwrap();
        assert_eq!(pack::decode(&bytes).unwrap().len(), 3);
        assert!(!String::from_utf8_lossy(&bytes).contains(&old.id));
        // Editing an imported row with the ordinary form must preserve that edit on Undo.
        s.press("dictionary-edit-1");
        s.update(|m| m.dictionary.draft.written.text = "edited".into());
        s.press("form-save");
        s.press("pack-undo");
        let after = s.services.settings();
        assert_eq!(after.dictionary.len(), 2);
        assert!(
            after
                .dictionary
                .iter()
                .any(|e| e.id == saved[1].id && e.written == "edited")
        );
        assert!(after.dictionary.contains(&old));
        assert!(!s.has("pack-undo"));
        s.press("pack-export");
        s.rt.resolve_file_dialog(Some(destination.clone())).unwrap();
        s.settle();
        assert!(s.text().contains(words.pack_name_taken));
        assert_eq!(std::fs::read(destination).unwrap(), bytes);
    }
}

#[test]
fn a_stale_review_cannot_restore_removed_words_or_revert_other_settings() {
    let mut s = Screen::open("pack-stale", &[]);
    let p = s._scratch.path().join("one.murmurwords");
    let incoming = entry("ignored", "New", DictionaryScope::Both);
    files::export(&p, std::slice::from_ref(&incoming)).unwrap();
    s.press("nav-dictionary");
    s.press("pack-open");
    s.press("pack-import");
    s.rt.resolve_file_dialog(Some(p)).unwrap();
    s.settle();
    // The view has not received the other writer's notification yet. Exercise the lock fence.
    let mut changed = (*s.services.settings()).clone();
    changed
        .dictionary
        .push(entry("local", "Local", DictionaryScope::Ja));
    changed.ui_language = UiLanguage::Ja;
    s.services.replace_settings(changed.clone());
    s.press("pack-apply");
    assert!(s.services.settings().dictionary == changed.dictionary);
    assert_eq!(s.services.settings().ui_language, UiLanguage::Ja);
    assert!(!s.has("pack-undo"));
}

#[test]
fn invalid_special_and_oversized_inputs_never_change_the_dictionary() {
    let mut s = Screen::open("pack-bad-file", &[]);
    let invalid = s._scratch.path().join("invalid");
    let oversized = s._scratch.path().join("oversized");
    std::fs::write(&invalid, b"{").unwrap();
    std::fs::File::create(&oversized)
        .unwrap()
        .set_len((pack::MAX_BYTES + 1) as u64)
        .unwrap();
    s.press("nav-dictionary");
    s.press("pack-open");
    for path in [invalid, oversized, s._scratch.path().into()] {
        s.press("pack-import");
        s.rt.resolve_file_dialog(Some(path)).unwrap();
        s.settle();
        assert!(!s.has("pack-apply"));
        assert!(s.services.settings().dictionary.is_empty());
    }
    #[cfg(unix)]
    {
        let link = s._scratch.path().join("symlink");
        let good = s._scratch.path().join("good");
        files::export(&good, &[entry("id", "valid", DictionaryScope::Both)]).unwrap();
        std::os::unix::fs::symlink(&good, &link).unwrap();
        assert!(matches!(files::read(&link), Err(pack::Error::File)));
        assert_eq!(files::export(&link, &[]), Err(pack::Error::NameTaken));
        assert_eq!(files::read(&good).unwrap().len(), 1);
    }
}
