//! Separate audio-file import subview, with explicit selection/consent. Neither
//! the existing captured-meeting selection nor its sharing routes are used.

use crate::i18n::{import_error, import_strings};
use crate::main_window::{ConfirmAction, Main, Tab};
use crate::theme::{Tokens, Tone, radius, space, text as type_};
use crate::ui::{self, Confirm};
use murmur_core::meetings::{TRANSCRIPT_RETENTION_MS, clock, ms_at_frame};
use murmur_runtime::adapters::store::{ImportId, ImportSummary};
use murmur_runtime::meetings::{ImportError, ImportSelection, ImportStatus, ImportView, Snapshot};
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;
use std::path::PathBuf;

type PickedImport = Result<(String, ImportSelection), ImportError>;
#[cfg(test)]
type DelayedPin = (u64, u64, PickedImport);

struct Pending {
    selection: ImportSelection,
    display_name: String,
    epoch: u64,
    ticket: u64,
}

#[derive(Default)]
pub(crate) struct Imports {
    pub(crate) active: bool,
    selection: Option<ImportId>,
    offset: u32,
    view: Option<ImportView>,
    epoch: Option<u64>,
    ticket: u64,
    read_ticket: u64,
    loading: bool,
    read_error: bool,
    pending: Option<Pending>,
    title: TextEdit,
    picker: Option<(u64, u64)>,
    #[cfg(target_os = "macos")]
    panel: Option<murmur_runtime::platform::macos::ImportPickerLease>,
    sheet_nonce: u64,
    pinning: bool,
    submitted: bool,
    local_error: Option<ImportError>,
}

impl Imports {
    pub(crate) fn close(&mut self) {
        self.cancel_panel();
        let ticket = self.ticket.wrapping_add(1);
        let read_ticket = self.read_ticket.wrapping_add(1);
        let sheet_nonce = self.sheet_nonce.wrapping_add(1);
        *self = Self {
            ticket,
            read_ticket,
            sheet_nonce,
            ..Self::default()
        };
    }

    fn current(&self, main: &Main, id: &ImportId, epoch: u64, ticket: u64) -> bool {
        self.active
            && !main.meeting_records_hidden
            && !main.quick_history.open
            && main.tab() == Tab::Meetings
            && self.ticket == ticket
            && self.selection.as_ref() == Some(id)
            && self.view.as_ref().is_some_and(|v| {
                v.epoch == epoch && v.detail.as_ref().is_some_and(|d| &d.summary.id == id)
            })
            && main.meetings().is_some_and(|m| m.import_epoch() == epoch)
    }

    fn invalidate_pending(&mut self) {
        self.cancel_panel();
        self.ticket = self.ticket.wrapping_add(1);
        self.pending = None;
        self.title = TextEdit::default();
        self.picker = None;
        self.pinning = false;
    }

    fn cancel_panel(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = self.panel.take() {
            panel.cancel();
        }
    }
}

impl Main {
    pub(crate) fn open_imports(&mut self) {
        if self.tab() != Tab::Meetings
            || !self.shows_meetings_tab()
            || self.meeting_records_hidden
            || self.quick_history.open
        {
            return;
        }
        self.imports.close();
        self.library.clear_private_forms();
        self.imports.active = true;
        self.sync_imports();
    }

    pub(crate) fn close_imports(&mut self) {
        self.imports.close();
        if self
            .confirm()
            .is_some_and(|request| matches!(request.action, ConfirmAction::DeleteImport(..)))
        {
            self.dismiss();
        }
    }

    /// Host snapshots can be delivered out of order. Check the actual small
    /// coordinator epoch, rather than letting a slow load revive a deleted row.
    pub(crate) fn sync_imports(&mut self) {
        if !self.imports.active || self.tab() != Tab::Meetings {
            return;
        }
        if self.meeting_records_hidden || self.quick_history.open {
            self.close_imports();
            return;
        }
        let Some(coordinator) = self.meetings().cloned() else {
            self.close_imports();
            return;
        };
        if !self.shows_meetings_tab() {
            self.close_imports();
            return;
        }
        let (epoch, status, _) = coordinator.import_state();
        let capture_busy = !coordinator.snapshot().state.accepts_start();
        if capture_busy {
            self.close_imports();
            return;
        }
        if self.imports.epoch != Some(epoch) {
            self.imports.invalidate_pending();
            self.imports.submitted = false;
            self.imports.local_error = None;
            self.imports.epoch = Some(epoch);
            if let ImportStatus::Completed(id) = status {
                self.imports.offset = 0;
                self.imports.selection = Some(id);
            }
            self.reload_imports();
        }
    }

    fn reload_imports(&mut self) {
        if !self.imports.active || self.meeting_records_hidden || self.quick_history.open {
            return;
        }
        let Some(coordinator) = self.meetings().cloned() else {
            return;
        };
        let epoch = coordinator.import_epoch();
        self.imports.epoch = Some(epoch);
        self.imports.read_ticket = self.imports.read_ticket.wrapping_add(1);
        let token = self.imports.read_ticket;
        let selected = self.imports.selection.clone();
        let offset = self.imports.offset;
        self.imports.loading = true;
        self.imports.view = None;
        self.imports.read_error = false;
        self.run(
            move || coordinator.import_page(selected.as_ref(), offset),
            move |main, result| {
                if !main.imports.active
                    || main.meeting_records_hidden
                    || main.quick_history.open
                    || main.imports.read_ticket != token
                    || main.tab() != Tab::Meetings
                {
                    return;
                }
                main.imports.loading = false;
                if !main.meetings().is_some_and(|m| m.import_epoch() == epoch) {
                    main.sync_imports();
                    return;
                }
                match result {
                    Ok(Some(view)) if view.epoch == epoch && view.offset == offset => {
                        if offset != 0 && view.records.is_empty() {
                            main.imports.offset = 0;
                            main.imports.selection = None;
                            main.reload_imports();
                            return;
                        }
                        if view.detail.is_none() {
                            main.imports.selection = None;
                        }
                        main.imports.view = Some(view);
                    }
                    _ => main.imports.read_error = true,
                }
            },
        );
    }

    fn page_imports(&mut self, epoch: u64, forward: bool) {
        if !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || !self.meetings().is_some_and(|m| m.import_epoch() == epoch)
        {
            return;
        }
        let Some(view) = self
            .imports
            .view
            .as_ref()
            .filter(|v| v.epoch == epoch && v.offset == self.imports.offset)
        else {
            return;
        };
        if forward && !view.has_more || !forward && view.offset == 0 {
            return;
        }
        let step = murmur_runtime::meetings::IMPORT_PAGE_SIZE;
        self.imports.offset = if forward {
            view.offset.saturating_add(step)
        } else {
            view.offset.saturating_sub(step)
        };
        self.imports.invalidate_pending();
        self.imports.selection = None;
        self.reload_imports();
    }

    fn select_import(&mut self, id: ImportId, epoch: u64) {
        if !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || !self.meetings().is_some_and(|m| m.import_epoch() == epoch)
            || !self
                .imports
                .view
                .as_ref()
                .is_some_and(|v| v.epoch == epoch && v.records.iter().any(|row| row.id == id))
        {
            return;
        }
        self.imports.invalidate_pending();
        self.imports.selection = Some(id);
        self.reload_imports();
    }

    /// Native panel returns a file path; never opens audio itself. The ticket
    /// belongs to this view AND coordinator epoch, even if the user navigates
    /// away while a picker is open.
    pub(crate) fn choose_import_file(&mut self) {
        if !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || self.imports.picker.is_some()
            || self.imports.pending.is_some()
            || self.imports.submitted
        {
            return;
        }
        let Some(meetings) = self.meetings() else {
            return;
        };
        let (epoch, status, _) = meetings.import_state();
        if status.busy() || !meetings.snapshot().state.accepts_start() {
            return;
        }
        self.imports.ticket = self.imports.ticket.wrapping_add(1);
        let ticket = self.imports.ticket;
        self.imports.picker = Some((ticket, epoch));
        self.imports.local_error = None;
        if let Some(handle) = self.handle() {
            #[cfg(target_os = "macos")]
            {
                use murmur_runtime::platform::macos::{
                    ImportPickerLease, choose_import_audio_file,
                };
                let Some(meetings) = self.meetings().cloned() else {
                    self.imports.picker = None;
                    return;
                };
                let lease = ImportPickerLease::new();
                self.imports.panel = Some(lease.clone());
                let ja = self.t().locale.tight();
                let message = import_strings(ja).picker_message;
                dispatch2::DispatchQueue::main().exec_async(move || {
                    let finished = handle.clone();
                    let pin_lease = lease.clone();
                    let shown = choose_import_audio_file(message, lease, move |path| {
                        if let Some(path) = path {
                            // Begin the metadata-only pin directly from selection
                            // completion, before any Rune event-hop, but never
                            // perform open/fstat on the AppKit main queue.
                            let work_lease = pin_lease.clone();
                            let work_meetings = meetings.clone();
                            let work_handle = finished.clone();
                            finished
                                .update(move |main: &mut Main, _| main.pin_started(ticket, epoch));
                            let spawned = std::thread::Builder::new()
                                .name("murmur-import-pin".into())
                                .spawn(move || {
                                    let result = (!work_lease.cancelled())
                                        .then(|| prepare_picker(&work_meetings, epoch, path, ja));
                                    let result = if work_lease.cancelled() { None } else { result };
                                    work_handle.update(move |main: &mut Main, _| {
                                        main.receive_import_picker(ticket, epoch, result)
                                    });
                                });
                            if spawned.is_err() {
                                finished.update(move |main: &mut Main, _| {
                                    main.receive_import_picker(
                                        ticket,
                                        epoch,
                                        Some(Err(ImportError::Storage)),
                                    )
                                });
                            }
                        } else {
                            finished.update(move |main: &mut Main, _| {
                                main.receive_import_picker(ticket, epoch, None)
                            });
                        }
                    });
                    if !shown {
                        handle.update(move |main: &mut Main, _tx| {
                            main.receive_import_picker(ticket, epoch, None)
                        });
                    }
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = handle;
                self.receive_import_picker(ticket, epoch, None);
            }
        }
        // A headless Runtime has no native dialog handle; tests emulate the
        // same selection pin and result delivery using synthetic fixtures.
    }

    fn pin_started(&mut self, ticket: u64, epoch: u64) {
        if self.imports.active
            && !self.meeting_records_hidden
            && !self.quick_history.open
            && self.tab() == Tab::Meetings
            && self.imports.picker == Some((ticket, epoch))
            && self.meetings().is_some_and(|m| m.import_epoch() == epoch)
        {
            self.imports.pinning = true;
        }
    }

    fn receive_import_picker(&mut self, ticket: u64, epoch: u64, result: Option<PickedImport>) {
        if self.imports.picker != Some((ticket, epoch))
            || !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || self.tab() != Tab::Meetings
            || !self.meetings().is_some_and(|m| m.import_epoch() == epoch)
        {
            self.sync_imports();
            return;
        }
        self.imports.picker = None;
        self.imports.pinning = false;
        #[cfg(target_os = "macos")]
        {
            self.imports.panel = None;
        }
        match result {
            Some(Ok((display_name, selection))) => {
                self.imports.pending = Some(Pending {
                    selection,
                    display_name,
                    epoch,
                    ticket,
                })
            }
            Some(Err(error)) => self.imports.local_error = Some(error),
            None => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn import_picker_result(&mut self, ticket: u64, epoch: u64, path: Option<PathBuf>) {
        if self.imports.picker != Some((ticket, epoch))
            || !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || self.tab() != Tab::Meetings
            || !self.meetings().is_some_and(|m| m.import_epoch() == epoch)
        {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        let ja = self.t().locale.tight();
        let prepared = path.map(|path| prepare_picker(&meetings, epoch, path, ja));
        self.receive_import_picker(ticket, epoch, prepared);
    }

    fn confirm_import(&mut self, ticket: u64, epoch: u64) {
        if !self.imports.active
            || self.meeting_records_hidden
            || self.quick_history.open
            || self.imports.ticket != ticket
            || self.tab() != Tab::Meetings
            || !self.meetings().is_some_and(|m| m.import_epoch() == epoch)
            || !self
                .imports
                .pending
                .as_ref()
                .is_some_and(|p| p.ticket == ticket && p.epoch == epoch)
        {
            return;
        }
        let Some(pending) = self.imports.pending.take() else {
            return;
        };
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        self.imports.submitted = true;
        let title = std::mem::take(&mut self.imports.title.text);
        self.imports.title = TextEdit::default();
        self.run(
            move || meetings.start_import(epoch, pending.selection, &title),
            move |main, result| {
                if main.imports.active
                    && !main.meeting_records_hidden
                    && main.imports.ticket == ticket
                {
                    main.imports.submitted = false;
                    if let Err(error) = result {
                        main.imports.local_error = Some(error);
                    }
                }
                main.meetings_changed();
                main.sync_imports();
            },
        );
    }

    fn request_import_delete(&mut self, id: ImportId, epoch: u64, ticket: u64) {
        if !self.imports.current(self, &id, epoch, ticket) {
            return;
        }
        self.imports.sheet_nonce = self.imports.sheet_nonce.wrapping_add(1);
        let nonce = self.imports.sheet_nonce;
        let s = import_strings(self.t().locale.tight());
        self.ask(
            Confirm {
                key: "confirm-import-delete",
                title: s.delete_title.to_owned(),
                body: s.delete_body.to_owned(),
                confirm_label: s.delete.to_owned(),
                cancel_label: self.t().common.cancel.to_owned(),
                destructive: true,
            },
            ConfirmAction::DeleteImport(id, epoch, ticket, nonce),
        );
    }

    pub(crate) fn delete_import_record(&mut self, id: ImportId, epoch: u64, ticket: u64) {
        if !self.imports.current(self, &id, epoch, ticket) {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        self.imports.invalidate_pending();
        self.imports.selection = None;
        self.imports.view = None;
        self.imports.loading = true;
        self.run(
            move || meetings.delete_import(&id, epoch),
            |main, result| {
                let s = import_strings(main.t().locale.tight());
                main.toast(if matches!(result, Ok(true)) {
                    s.deleted
                } else {
                    s.changed
                });
                main.meetings_changed();
                main.reload_imports();
            },
        );
    }

    fn copy_import_record(&mut self, id: ImportId, epoch: u64, ticket: u64) {
        if !self.imports.current(self, &id, epoch, ticket) {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        let ja = self.t().locale.tight();
        self.run(
            move || meetings.copy_import(&id, epoch, ja),
            |main, result| {
                let s = import_strings(main.t().locale.tight());
                main.toast(if matches!(result, Ok(true)) {
                    s.copied
                } else {
                    s.changed
                });
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn prepare_delayed_synthetic_pin(&mut self, path: PathBuf) -> Option<DelayedPin> {
        let (ticket, epoch) = self.imports.picker?;
        self.pin_started(ticket, epoch);
        let meetings = self.meetings()?;
        Some((
            ticket,
            epoch,
            prepare_picker(meetings, epoch, path, self.t().locale.tight()),
        ))
    }

    #[cfg(test)]
    pub(crate) fn finish_delayed_synthetic_pin(
        &mut self,
        ticket: u64,
        epoch: u64,
        result: PickedImport,
    ) {
        self.receive_import_picker(ticket, epoch, Some(result));
    }

    #[cfg(test)]
    pub(crate) fn simulate_visible_import_page_expiry(&mut self) {
        if let Some(view) = &mut self.imports.view {
            for record in &mut view.records {
                record.created_at_ms = current_cutoff() - 1;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn synthetic_import_picker_ticket(&self) -> Option<(u64, u64)> {
        self.imports.picker
    }

    #[cfg(test)]
    pub(crate) fn complete_synthetic_import_picker(&mut self, path: Option<PathBuf>) {
        if let Some((ticket, epoch)) = self.imports.picker {
            self.import_picker_result(ticket, epoch, path);
        }
    }
}

fn prepare_picker(
    meetings: &murmur_runtime::meetings::Meetings,
    epoch: u64,
    path: PathBuf,
    ja: bool,
) -> Result<(String, ImportSelection), ImportError> {
    // Only a short transient basename is visible in the consent card. The
    // title stays blank and neither path nor original filename is persisted.
    let display_name = path.file_name().and_then(|name| name.to_str()).map(|name| {
        let mut safe = name.chars().filter(|c| !c.is_control()
            && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
        let mut short = safe.by_ref().take(32).collect::<String>();
        if safe.next().is_some() { short.push('…'); }
        short
    }).filter(|name| !name.is_empty()).unwrap_or_else(|| import_strings(ja).selected_file.to_owned());
    let selection = meetings.inspect_import(epoch, path)?;
    Ok((display_name, selection))
}

fn current_cutoff() -> i64 {
    chrono::Utc::now()
        .timestamp_millis()
        .saturating_sub(TRANSCRIPT_RETENTION_MS as i64)
}

fn record_title(record: &ImportSummary) -> String {
    record
        .title
        .clone()
        .unwrap_or_else(|| super::library::local_time(record.created_at_ms, "%Y-%m-%d %H:%M"))
}

pub(super) fn view(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let ja = main.t().locale.tight();
    let s = import_strings(ja);
    let (epoch, status, job) = main.meetings().map(|m| m.import_state()).unwrap_or((
        snapshot.import_epoch,
        snapshot.import_status.clone(),
        snapshot.import_job_id.clone(),
    ));
    let busy = status.busy();
    let disabled = busy
        || main.imports.pending.is_some()
        || main.imports.picker.is_some()
        || main.imports.submitted
        || !snapshot.state.accepts_start();
    let header = ui::view_header(t, s.title.to_owned(), None)
        .child(el().grow(1.0))
        .child(ui::button(
            t,
            "import-back",
            s.back,
            false,
            false,
            Main::close_imports,
        ));
    if let Some(pending) = &main.imports.pending
        && pending.epoch == epoch
        && !busy
    {
        let ticket = pending.ticket;
        let field = TextInput::new(&main.imports.title)
            .label(s.title_label)
            .placeholder(s.title_hint)
            .width(Some(240.0))
            .on_edit(|main: &mut Main| &mut main.imports.title)
            .build(&main.kit());
        // Only the active confirmation is shown: older success/error cards
        // cannot push its fixed actions off a small window. Long filenames
        // are abbreviated; the body scrolls independently of the actions.
        let body = col()
            .key("import-consent-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S2)
            .scroll(rune::ScrollSpec::default())
            .child(
                text(format!("{}: {}", s.selected_file, pending.display_name))
                    .key("import-chosen-name")
                    .font(type_::BODY_STRONG)
                    .wrap(),
            )
            .child(text(s.consent).font(type_::BODY).wrap())
            .child(text(s.help).font(type_::SMALL).color(t.ink2).wrap())
            .child(text(s.title_label).font(type_::SMALL).color(t.ink2))
            .child(el().key("import-title-field").child(field));
        let actions = row()
            .key("import-consent-actions")
            .gap(space::S2)
            .items_center()
            .child(ui::button(
                t,
                "import-confirm",
                s.confirm,
                true,
                murmur_core::meetings::marker_label(&main.imports.title.text).is_none(),
                move |m: &mut Main| m.confirm_import(ticket, epoch),
            ))
            .child(ui::button(
                t,
                "import-discard",
                main.t().common.cancel,
                false,
                false,
                |m: &mut Main| m.imports.invalidate_pending(),
            ));
        return col()
            .key("screen-imports")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S3)
            .child(header)
            .child(
                ui::padded_panel(t)
                    .key("import-consent")
                    .grow(1.0)
                    .min_h(0.0)
                    .child(body)
                    .child(actions),
            );
    }
    let controls = row()
        .w_full()
        .items_center()
        .gap(space::S2)
        .child(ui::badge(t, "import-local", s.local, Tone::Accent))
        .child(el().grow(1.0))
        .child(ui::button(
            t,
            "import-choose",
            s.choose,
            true,
            disabled,
            Main::choose_import_file,
        ));
    let mut screen = col()
        .key("screen-imports")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(header)
        .child(
            ui::padded_panel(t)
                .key("import-info-card")
                .child(controls)
                .child(text(s.help).font(type_::SMALL).color(t.ink2).wrap()),
        );
    let phase = if main.imports.submitted || main.imports.pinning {
        Some((s.inspecting.to_owned(), false))
    } else {
        match &status {
            ImportStatus::Idle => None,
            ImportStatus::Converting => Some((s.converting.to_owned(), false)),
            ImportStatus::Transcribing { done, total } => Some((
                format!(
                    "{}  {}%",
                    s.transcribing,
                    (u64::from(*done) * 100 / u64::from((*total).max(1))).min(100)
                ),
                false,
            )),
            ImportStatus::Cancelling => Some((s.cancelling.to_owned(), false)),
            ImportStatus::Completed(_) => Some((s.complete.to_owned(), false)),
            ImportStatus::Failed(error) => Some((import_error(ja, *error).to_owned(), true)),
        }
    };
    let local_error = main
        .imports
        .local_error
        .map(|error| (import_error(ja, error).to_owned(), true));
    if let Some((message, error)) = local_error.or(phase) {
        let mut line = row().items_center().w_full().gap(space::S2).child(
            text(message)
                .key("import-status")
                .role("status")
                .font(type_::BODY_STRONG)
                .color(if error { t.yellow } else { t.ink })
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        );
        if let Some(job) = job
            && busy
            && status != ImportStatus::Cancelling
        {
            line = line.child(ui::button(
                t,
                "import-cancel-worker",
                main.t().common.cancel,
                false,
                false,
                move |main: &mut Main| {
                    if let Some(m) = main.meetings() {
                        m.cancel_import(&job);
                    }
                    main.meetings_changed();
                },
            ));
        }
        if main.imports.pinning {
            line = line.child(ui::button(
                t,
                "import-cancel-pin",
                main.t().common.cancel,
                false,
                false,
                |m: &mut Main| m.imports.invalidate_pending(),
            ));
        }
        let mut card = ui::padded_panel(t).key("import-status-card").child(line);
        if status == ImportStatus::Cancelling {
            card = card.child(
                text(s.cancelling_help)
                    .font(type_::SMALL)
                    .color(t.ink2)
                    .wrap(),
            );
        }
        screen = screen.child(card);
    }
    screen.child(library(main, t, epoch))
}

fn library(main: &Main, t: Tokens, epoch: u64) -> El {
    let s = import_strings(main.t().locale.tight());
    let cutoff = current_cutoff();
    let view = main.imports.view.as_ref().filter(|v| v.epoch == epoch);
    // One full-width empty state, not two competing narrow-column messages.
    // At 720x480 a Japanese empty label cannot fit the 160-point list column.
    if !main.imports.loading
        && !main.imports.read_error
        && view
            .is_some_and(|v| v.offset == 0 && !v.records.iter().any(|r| r.created_at_ms >= cutoff))
    {
        return col()
            .key("import-empty-library")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S2)
            .child(ui::section_header(t, s.library))
            .child(
                ui::padded_panel(t)
                    .key("import-empty-panel")
                    .grow(1.0)
                    .min_h(0.0)
                    .child(ui::empty_state(t, s.empty.to_owned(), Some(s.choose))),
            );
    }
    let mut list = col()
        .key("import-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S1)
        .scroll(rune::ScrollSpec::default());
    if main.imports.loading {
        list = list.child(ui::empty_state(t, main.t().common.loading.to_owned(), None));
    } else if main.imports.read_error {
        list = list
            .child(ui::empty_state(t, s.read_failed.to_owned(), None))
            .child(ui::button(
                t,
                "import-reload",
                main.t().common.retry,
                false,
                false,
                Main::reload_imports,
            ));
    } else if let Some(view) = view {
        for (index, record) in view
            .records
            .iter()
            .filter(|r| r.created_at_ms >= cutoff)
            .enumerate()
        {
            let id = record.id.clone();
            let selected = main.imports.selection.as_ref() == Some(&id);
            let title = record_title(record);
            let duration = clock(ms_at_frame(record.duration_frames));
            list = list.child(
                col()
                    .key(format!("import-row-{index}"))
                    .w_full()
                    .padding(space::S2)
                    .gap(space::S1)
                    .radius(radius::SM)
                    .fill(if selected { t.fill_active } else { t.fill })
                    .border(1.0, if selected { t.glass_edge } else { t.hairline })
                    .hover(if selected {
                        t.fill_active
                    } else {
                        t.fill_hover
                    })
                    .role("button")
                    .label(format!("{title}, {duration}"))
                    .focusable(true)
                    .on_press(move |m: &mut Main| m.select_import(id.clone(), epoch))
                    .child(text(title).font(type_::BODY_STRONG).wrap())
                    .child(text(duration).font(type_::NUMERIC_SMALL).color(t.ink2)),
            );
        }
    }
    if view.is_some_and(|v| v.offset != 0 && !v.records.iter().any(|r| r.created_at_ms >= cutoff)) {
        list = list.child(text(s.empty).font(type_::SMALL).color(t.ink2).wrap());
    }
    let detail = view.and_then(|v| v.detail.as_ref()).filter(|d| {
        d.summary.created_at_ms >= cutoff && main.imports.selection.as_ref() == Some(&d.summary.id)
    });
    let mut right = col()
        .key("import-detail")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .gap(space::S2);
    if let Some(detail) = detail {
        let id = detail.summary.id.clone();
        let copy = id.clone();
        let ticket = main.imports.ticket;
        right = right
            .child(
                text(record_title(&detail.summary))
                    .font(type_::BODY_STRONG)
                    .wrap(),
            )
            .child(
                text(s.mixed)
                    .key("import-origin")
                    .font(type_::SMALL)
                    .color(t.ink2)
                    .wrap(),
            )
            .child(
                row()
                    .gap(space::S2)
                    .child(ui::button(
                        t,
                        "import-copy",
                        s.copy,
                        false,
                        false,
                        move |m: &mut Main| m.copy_import_record(copy.clone(), epoch, ticket),
                    ))
                    .child(ui::button(
                        t,
                        "import-delete",
                        s.delete,
                        false,
                        false,
                        move |m: &mut Main| m.request_import_delete(id.clone(), epoch, ticket),
                    )),
            );
        let mut transcript = col()
            .key("import-transcript")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S2)
            .scroll(rune::ScrollSpec::default());
        for turn in &detail.turns {
            transcript = transcript.child(
                col()
                    .key(format!("import-turn-{}", turn.ordinal.0))
                    .w_full()
                    .gap(space::S1)
                    .padding(space::S2)
                    .child(
                        text(format!(
                            "{} – {}",
                            clock(ms_at_frame(turn.start_frame)),
                            clock(ms_at_frame(turn.end_frame))
                        ))
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink2),
                    )
                    .child(
                        text(turn.text.clone())
                            .font(type_::BODY)
                            .color(t.ink)
                            .wrap(),
                    ),
            );
        }
        right = right.child(transcript);
    } else {
        right = right.child(ui::empty_state(t, s.empty_detail.to_owned(), None));
    }
    let mut left = col()
        .w(160.0)
        .min_w(135.0)
        .h_full()
        .min_h(0.0)
        .gap(space::S2)
        .child(ui::section_header(t, s.library))
        .child(list);
    if let Some(view) = view
        && (view.offset != 0 || view.has_more)
    {
        left = left.child(
            row()
                .gap(space::S1)
                .items_center()
                .child(ui::button(
                    t,
                    "import-prev",
                    s.previous,
                    false,
                    view.offset == 0,
                    move |m: &mut Main| m.page_imports(epoch, false),
                ))
                .child(ui::button(
                    t,
                    "import-next",
                    s.next,
                    false,
                    !view.has_more,
                    move |m: &mut Main| m.page_imports(epoch, true),
                )),
        );
    }
    row()
        .key("import-library")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(left)
        .child(right)
}
