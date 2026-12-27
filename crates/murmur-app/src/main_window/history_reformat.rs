//! The two explicit history operations. Building a preview only reads the stored row. Copy
//! resolves the same row and mode again instead of trusting an old view or the user's pasteboard.

use std::sync::Arc;

use super::{Main, Tab};
use crate::views::history::reformat::{Choice, CopyPermit, Preview};
use murmur_runtime::app::App;

impl Main {
    pub(crate) fn start_reformat(&mut self, id: &str, choice: Choice) {
        if self.tab != Tab::History || !self.settings.history_reformat_enabled {
            return;
        }
        let Some(services) = self.services.clone() else {
            return;
        };
        let id = id.to_owned();
        let ticket = self.history.reformat.start(&id, choice);
        self.run(
            move || {
                let row = services.store().get(&id).ok()??;
                Preview::build(&row, &services.settings(), choice)
            },
            move |main, result| {
                if !main.history.reformat.accepts(ticket) {
                    return;
                }
                let result = result.filter(|p| {
                    main.tab == Tab::History
                        && main
                            .snapshot()
                            .and_then(|s| s.history.as_ref())
                            .is_some_and(|page| {
                                page.items.iter().any(|r| p.matches(r, main.settings()))
                            })
                });
                if let Some(preview) = result {
                    main.history.reformat.preview = Some(Arc::new(preview));
                } else {
                    main.history.reformat.close();
                    main.toast(main.t().history_reformat().unavailable);
                }
            },
        );
    }

    pub(crate) fn copy_history_reformat(&mut self, preview: Arc<Preview>) {
        if self.tab != Tab::History
            || !self
                .history
                .reformat
                .preview
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &preview))
        {
            return;
        }
        let Some(services) = self.services.clone() else {
            return;
        };
        let permit = self.history.reformat.copy_permit();
        let receipt = permit.clone();
        self.run(
            move || {
                copy_checked(
                    &services,
                    &preview,
                    &permit,
                    murmur_runtime::platform::macos::secure_input_enabled,
                    |body| murmur_runtime::adapters::output::copy_text(body).map_err(|_| ()),
                )
            },
            move |main, result| {
                if !receipt.current() {
                    return;
                }
                let words = main.t().history_reformat();
                match result {
                    Ok(()) => main.toast(main.t().common.copied),
                    Err(CopyError::SecureInput) => main.toast(words.secure),
                    Err(CopyError::Clipboard) => main.toast(words.clipboard),
                    Err(CopyError::Unavailable) => {
                        main.toast(words.unavailable);
                        main.refresh();
                    }
                }
            },
        );
    }
}

pub(super) enum CopyError {
    Unavailable,
    SecureInput,
    Clipboard,
}

pub(super) fn copy_checked(
    app: &App,
    preview: &Preview,
    permit: &CopyPermit,
    secure_input: impl Fn() -> bool,
    copy: impl FnOnce(&str) -> Result<(), ()>,
) -> Result<(), CopyError> {
    permit
        .serialized(|| {
            if secure_input() {
                return Err(CopyError::SecureInput);
            }
            let row = app
                .store()
                .get(&preview.id)
                .map_err(|_| CopyError::Unavailable)?
                .ok_or(CopyError::Unavailable)?;
            let body = preview.output().ok_or(CopyError::Unavailable)?;
            if !preview.matches(&row, &app.settings()) || !permit.current() {
                return Err(CopyError::Unavailable);
            }
            if secure_input() {
                return Err(CopyError::SecureInput);
            }
            if !permit.current() {
                return Err(CopyError::Unavailable);
            }
            // Once the OS call itself has started, it cannot be revoked. A later copy waits
            // off the UI thread for it and therefore always lands last.
            copy(body).map_err(|()| CopyError::Clipboard)
        })
        .unwrap_or(Err(CopyError::Unavailable))
}
