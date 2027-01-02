use super::*;
use murmur_core::settings::DictationStyle::{Casual, Plain, Polished};

const TARGET: Target = Target {
    process_instance: 1,
    window: 2,
    tab: 3,
    document: 4,
    field: 5,
    continuity: 6,
};

fn safe() -> Surface<'static> {
    Surface {
        signed_browser: BROWSER,
        permission: Some(true),
        private_tab: Some(false),
        secure_input: Some(false),
        editable_nonsecret: Some(true),
        target: Some(TARGET),
    }
}

struct Fixture {
    before: Option<Surface<'static>>,
    at_read: Option<Surface<'static>>,
    origin: Option<Authority<'static>>,
    after: Option<Surface<'static>>,
    surfaces: usize,
    authorities: usize,
}

impl Fixture {
    fn regular() -> Self {
        Self {
            before: Some(safe()),
            at_read: Some(safe()),
            after: Some(safe()),
            origin: Some(Authority {
                target: TARGET,
                https: true,
                userinfo_absent: Some(true),
                port: Some(443),
                hostname: "Docs.Example.Test.",
            }),
            surfaces: 0,
            authorities: 0,
        }
    }
}

impl Source for Fixture {
    fn surface(&mut self) -> Option<Surface<'_>> {
        self.surfaces += 1;
        if self.surfaces % 2 == 1 {
            self.before
        } else {
            self.after
        }
    }
    fn authority(&mut self, target: Target) -> Option<Authority<'_>> {
        if self.at_read?.eligible()? != target {
            return None;
        }
        self.authorities += 1;
        self.origin
    }
}

fn enabled() -> Lab {
    let mut lab = Lab::default();
    assert!(lab.configure(&[
        ("docs.example.test", Polished),
        ("chat.example.test", Casual)
    ]));
    lab
}

#[test]
fn explicit_enrolment_exact_host_and_known_safe_context() {
    let mut lab = enabled();
    let mut f = Fixture::regular();
    let t = lab.begin(true, &mut f).expect("matching fixture");
    assert_eq!(lab.finish(t, &mut f), Finish::Preview(Polished));
    assert_eq!((f.surfaces, f.authorities), (4, 2));
}

#[test]
fn disabled_and_explicit_mode_never_probe_browser() {
    for (mut lab, automatic) in [(Lab::default(), true), (enabled(), false)] {
        let mut f = Fixture::regular();
        assert!(lab.begin(automatic, &mut f).is_none());
        assert_eq!((f.surfaces, f.authorities), (0, 0));
    }
}

fn blocked_surfaces() -> Vec<Option<Surface<'static>>> {
    let s = safe();
    vec![
        None,
        Some(Surface {
            signed_browser: "com.apple.Safari",
            ..s
        }),
        Some(Surface {
            signed_browser: "com.google.Chrome.beta",
            ..s
        }),
        Some(Surface {
            permission: None,
            ..s
        }),
        Some(Surface {
            permission: Some(false),
            ..s
        }),
        Some(Surface {
            private_tab: None,
            ..s
        }),
        Some(Surface {
            private_tab: Some(true),
            ..s
        }),
        Some(Surface {
            secure_input: None,
            ..s
        }),
        Some(Surface {
            secure_input: Some(true),
            ..s
        }),
        Some(Surface {
            editable_nonsecret: None,
            ..s
        }),
        Some(Surface {
            editable_nonsecret: Some(false),
            ..s
        }),
        Some(Surface { target: None, ..s }),
        Some(Surface {
            target: Some(Target { tab: 0, ..TARGET }),
            ..s
        }),
    ]
}

#[test]
fn refused_contexts_never_read_an_authority_at_start_or_finish() {
    for blocked in blocked_surfaces() {
        let mut f = Fixture::regular();
        f.before = blocked;
        assert!(enabled().begin(true, &mut f).is_none());
        assert_eq!(f.authorities, 0);

        let mut lab = enabled();
        let t = lab.begin(true, &mut Fixture::regular()).unwrap();
        let mut f = Fixture::regular();
        f.before = blocked;
        assert_eq!(lab.finish(t, &mut f), Finish::OriginalForManualCopy);
        assert_eq!(f.authorities, 0);
    }
}

#[test]
fn cannot_accept_unknown_private_or_replaced_target_after_read() {
    for after in blocked_surfaces().into_iter().chain([Some(Surface {
        target: Some(Target {
            document: 99,
            ..TARGET
        }),
        ..safe()
    })]) {
        let mut f = Fixture::regular();
        f.after = after;
        assert!(enabled().begin(true, &mut f).is_none());
        assert_eq!(f.authorities, 1);
        let mut lab = enabled();
        let t = lab.begin(true, &mut Fixture::regular()).unwrap();
        let mut f = Fixture::regular();
        f.after = after;
        assert_eq!(lab.finish(t, &mut f), Finish::OriginalForManualCopy);
    }
}

#[test]
fn invalid_host_inputs_and_oversize_limits_fail_closed() {
    for name in [
        "",
        ".",
        "localhost",
        "*.example.test",
        "docs..test",
        "docs.example.test..",
        "-docs.test",
        "docs-.test",
        "docs.test/",
        "https://docs.test",
        "docs.test?term",
        "docs.test:443",
        "docs.test#anchor",
        "user@docs.test",
        "docs.test%2e",
        "docs.test\0",
        " docs.test",
        "docs.例",
        "XN--name.test",
        "docs.xn--test",
        "127.0.0.1",
        "[::1]",
        "docs.123",
    ] {
        assert!(host(name).is_none());
    }
    assert!(host(&format!("{}.test", "x".repeat(64))).is_none());
    assert!(host(&vec!["x".repeat(63); 4].join(".")).is_none());
}

#[test]
fn exact_only_no_sibling_subdomain_or_superdomain_and_no_late_enrolment() {
    for host in [
        "sub.docs.example.test",
        "example.test",
        "docs.example.test.other.test",
        "unlisted.test",
        "DOCS-EXAMPLE.TEST",
    ] {
        let mut f = Fixture::regular();
        f.origin.as_mut().unwrap().hostname = host;
        assert!(enabled().begin(true, &mut f).is_none());
    }
}

#[test]
fn require_committed_https_standard_port_and_bound_browser_reply() {
    for change in 0..5 {
        let mut f = Fixture::regular();
        match change {
            0 => f.origin = None,
            1 => f.origin.as_mut().unwrap().port = Some(8443),
            2 => f.origin.as_mut().unwrap().https = false,
            3 => f.origin.as_mut().unwrap().target.tab += 1,
            _ => f.origin.as_mut().unwrap().hostname = "docs.example.test/private?q=test",
        }
        assert!(enabled().begin(true, &mut f).is_none());
    }
    let mut f = Fixture::regular();
    f.origin.as_mut().unwrap().port = None;
    assert!(enabled().begin(true, &mut f).is_some());
}

#[test]
fn movement_or_continuity_break_uses_original_without_reading_new_site() {
    for target in [
        Target {
            process_instance: 99,
            ..TARGET
        },
        Target {
            window: 99,
            ..TARGET
        },
        Target { tab: 99, ..TARGET },
        Target {
            document: 99,
            ..TARGET
        },
        Target {
            field: 99,
            ..TARGET
        },
        Target {
            continuity: 99,
            ..TARGET
        },
    ] {
        let mut lab = enabled();
        let t = lab.begin(true, &mut Fixture::regular()).unwrap();
        let mut moved = Fixture::regular();
        moved.before.as_mut().unwrap().target = Some(target);
        assert_eq!(lab.finish(t, &mut moved), Finish::OriginalForManualCopy);
        assert_eq!(moved.authorities, 0);
    }
}

#[test]
fn another_matching_site_cannot_replace_the_recording_start_style() {
    let mut lab = enabled();
    let t = lab.begin(true, &mut Fixture::regular()).unwrap();
    let mut f = Fixture::regular();
    f.origin.as_mut().unwrap().hostname = "chat.example.test";
    assert_eq!(lab.finish(t, &mut f), Finish::OriginalForManualCopy);
}

#[test]
fn revocation_then_same_reenrolment_does_not_revive_ticket() {
    let mut lab = enabled();
    let t = lab.begin(true, &mut Fixture::regular()).unwrap();
    assert!(lab.configure(&[]));
    assert!(lab.configure(&[("docs.example.test", Polished)]));
    let mut f = Fixture::regular();
    assert_eq!(lab.finish(t, &mut f), Finish::Inactive);
    assert_eq!((f.surfaces, f.authorities), (0, 0));
}

#[test]
fn stale_completion_cannot_consume_new_session_and_failed_replacement_disables() {
    let mut lab = enabled();
    let t1 = lab.begin(true, &mut Fixture::regular()).unwrap();
    let t2 = lab.begin(true, &mut Fixture::regular()).unwrap();
    let mut f = Fixture::regular();
    assert_eq!(lab.finish(t1, &mut f), Finish::Inactive);
    assert_eq!(f.surfaces, 0);
    assert_eq!(lab.finish(t2, &mut f), Finish::Preview(Polished));
    for invalid in [
        vec![
            ("docs.example.test", Plain),
            ("Docs.Example.Test.", Polished),
        ],
        vec![("bad host", Plain)],
        vec![("site.test", Plain); MAX_DICTATION_PROFILES + 1],
    ] {
        let mut lab = enabled();
        let t = lab.begin(true, &mut Fixture::regular()).unwrap();
        assert!(!lab.configure(&invalid));
        let mut f = Fixture::regular();
        assert_eq!(lab.finish(t, &mut f), Finish::Inactive);
        assert!(lab.begin(true, &mut f).is_none());
        assert_eq!(f.surfaces, 0);
    }
}

#[test]
fn tickets_do_not_cross_policy_instances() {
    let mut first = enabled();
    let mut next = enabled();
    let old = first.begin(true, &mut Fixture::regular()).unwrap();
    let current = next.begin(true, &mut Fixture::regular()).unwrap();
    let mut f = Fixture::regular();
    assert_eq!(next.finish(old, &mut f), Finish::Inactive);
    assert_eq!(f.surfaces, 0);
    assert_eq!(next.finish(current, &mut f), Finish::Preview(Polished));
}

#[test]
fn enrolled_chat_and_plain_styles_are_not_guessed_from_the_page() {
    for (name, style) in [("chat.example.test", Casual), ("docs.example.test", Plain)] {
        let mut lab = Lab::default();
        assert!(lab.configure(&[(name, style)]));
        let mut f = Fixture::regular();
        f.origin.as_mut().unwrap().hostname = name;
        let t = lab.begin(true, &mut f).unwrap();
        assert_eq!(lab.finish(t, &mut f), Finish::Preview(style));
    }
}

#[test]
fn absent_userinfo_must_be_proven_separately_from_parsed_hostname() {
    // A parsed hostname is identical with or without URL userinfo.
    for proof in [None, Some(false)] {
        let mut f = Fixture::regular();
        f.origin.as_mut().unwrap().userinfo_absent = proof;
        assert!(enabled().begin(true, &mut f).is_none());
        let mut lab = enabled();
        let ticket = lab.begin(true, &mut Fixture::regular()).unwrap();
        let mut f = Fixture::regular();
        f.origin.as_mut().unwrap().userinfo_absent = proof;
        assert_eq!(lab.finish(ticket, &mut f), Finish::OriginalForManualCopy);
    }
}

#[test]
fn revoked_or_moved_at_adapter_read_never_fetches_the_hostname() {
    for barrier in blocked_surfaces().into_iter().chain([Some(Surface {
        target: Some(Target {
            continuity: 77,
            ..TARGET
        }),
        ..safe()
    })]) {
        let mut f = Fixture::regular();
        f.at_read = barrier;
        assert!(enabled().begin(true, &mut f).is_none());
        assert_eq!(f.authorities, 0);
        let mut lab = enabled();
        let ticket = lab.begin(true, &mut Fixture::regular()).unwrap();
        let mut f = Fixture::regular();
        f.at_read = barrier;
        assert_eq!(lab.finish(ticket, &mut f), Finish::OriginalForManualCopy);
        assert_eq!(f.authorities, 0);
    }
}
