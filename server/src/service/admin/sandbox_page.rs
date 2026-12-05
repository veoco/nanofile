//! The Sandbox settings page: what this host actually gives.
//!
//! The page measures this host rather than asserting protection, so the probe and
//! the view model that presents it live in the service layer: the settings page
//! adapter resolves the feature switches and runs this on a blocking thread.
//!
//! The page is rendered by `sysadmin/settings.html`; the `sandbox.*` keys name
//! locale entries, so the copy itself stays in the i18n files.

use crate::i18n::I18n;
use crate::sandbox::{JobVerdict, Profile, Protections, worker};

/// What this host actually gives, for the Sandbox page: one band per measured
/// profile, each with its own state and four items.
///
/// Every value comes from the report a confined child printed, so the page cannot
/// claim protection the host does not provide; the master switch is separate.
pub struct SandboxView {
    /// The profiles the page measured, in the order it lists them.
    pub profiles: Vec<SandboxProfileView>,
    /// The raw reports, one per profile, so the disclosure can label them.
    pub raw: Vec<SandboxRawView>,
}

/// One profile's own band: what it is for, whether it runs, and its protections.
pub struct SandboxProfileView {
    /// Stable identifier: `documents`, `media` or `faces`.
    pub id: &'static str,
    pub title_key: &'static str,
    /// One line naming what the profile serves, already translated.
    pub uses: String,
    pub icon: &'static str,
    /// Whether the host answered for this profile at all: not the same question
    /// as the state, which says whether it runs. A probe that never reported
    /// leaves the band with a state and nothing under it.
    pub measured: bool,
    pub state: SandboxStateView,
    /// The four items, in the order the report carries them.
    pub items: Vec<SandboxItemView>,
}

/// Whether one profile runs, and why not when it does not.
///
/// Not the same question as an item: a profile can have every protection and not
/// run, and can run with one missing.
pub struct SandboxStateView {
    pub label: String,
    /// `badge-green` when it runs, `badge-red` when the host cannot, `badge-gray`
    /// otherwise.
    pub class: &'static str,
    /// Why it does not run, when it does not.
    pub reason: Option<String>,
    /// Where to go to fix it, when the fix is a setting on another page.
    pub action: Option<SandboxActionView>,
}

/// A link to the page that owns the setting a state names.
pub struct SandboxActionView {
    pub href: &'static str,
    pub label_key: &'static str,
}

/// One protection: whether it is in place, how much it matters, and what its absence means.
pub struct SandboxItemView {
    /// The report's own token: `limits`, `files`, `network` or `process`.
    pub key: &'static str,
    pub label_key: &'static str,
    /// The mark the row leads with: a name, so the template owns the glyph.
    pub icon: &'static str,
    pub present: bool,
    /// Whether the item applies at all: the media profile's process item is not a gap.
    pub applicable: bool,
    /// The one item no profile may run without.
    pub required: bool,
    /// `badge-red` for a critical item that is missing, `badge-gray` otherwise.
    pub class: &'static str,
    /// 关键 / 重要 / 建议 — how much the item is worth, shown only when it is missing.
    pub severity: String,
    pub show_severity: bool,
    /// One sentence on what the absence opens, shown only when it is absent.
    pub impact: Option<String>,
    /// The profile's own explanation that the item cannot exist for it.
    pub note: Option<String>,
    /// The residuals that weaken this item, already translated.
    pub notes: Vec<String>,
}

/// One raw probe report, labelled so the two lines can be told apart.
pub struct SandboxRawView {
    pub id: &'static str,
    pub title_key: &'static str,
    pub detail: String,
}

/// The settings the Sandbox page needs before it can render the measurement.
///
/// Resolved by the caller: the settings service cannot cross into the blocking task.
pub struct SandboxInputs {
    pub enabled: bool,
    /// The effective value of `index.enabled`, which owns document extraction.
    pub index_enabled: bool,
    /// The effective value of `face_tags.enabled`, which owns the detector.
    pub face_tags_enabled: bool,
    /// The effective value of `ocr.enabled`, which owns the OCR pipeline.
    pub ocr_enabled: bool,
}

/// What this host actually gives, for the Sandbox page.
///
/// Every value is measured, not asserted, from confined children that printed
/// what took: the items say which protection is in place, the notes what the
/// platform still leaves open. It spawns children, so the caller hands it to
/// `spawn_blocking`; the answers are cached per profile.
///
/// The faces band is the one band a feature switch decides whether to *measure*
/// at all: the detector's probe runs a forward pass, and a host that never turns
/// people tags on should not pay seconds of startup on every settings visit.
pub fn load(t: &'static I18n, inputs: SandboxInputs) -> SandboxView {
    let documents = worker::page_answer(Profile::Documents);
    let media = worker::page_answer(Profile::Media);
    // Measured only while the feature is on: its state below says why a missing
    // measurement is not a host verdict.
    let faces = inputs
        .face_tags_enabled
        .then(|| worker::page_answer(Profile::Faces));
    // OCR needs both switches: the index it feeds and its own opt-in. Measuring it
    // costs a model load, so neither "off" pays for it.
    let ocr = (inputs.enabled && inputs.index_enabled && inputs.ocr_enabled)
        .then(|| worker::page_answer(Profile::Ocr));

    let profiles = vec![
        documents_profile(t, &documents, &inputs),
        media_profile(t, &media, inputs.enabled),
        faces_profile(t, faces.as_ref(), &inputs),
        ocr_profile(t, ocr.as_ref(), &inputs),
    ];
    let raw = vec![
        SandboxRawView {
            id: "documents",
            title_key: "sandbox.profile_documents",
            detail: report_detail(&documents),
        },
        SandboxRawView {
            id: "media",
            title_key: "sandbox.profile_media",
            detail: report_detail(&media),
        },
        SandboxRawView {
            id: "faces",
            title_key: "sandbox.profile_faces",
            detail: faces
                .as_ref()
                .map(report_detail)
                .unwrap_or_else(|| "not measured: face_tags.enabled is off".to_string()),
        },
        SandboxRawView {
            id: "ocr",
            title_key: "sandbox.profile_ocr",
            detail: ocr
                .as_ref()
                .map(report_detail)
                .unwrap_or_else(|| "not measured: ocr.enabled is off".to_string()),
        },
    ];

    SandboxView { profiles, raw }
}

/// One profile's band: its state, its items, and the notes on each item, attached
/// to the item they weaken rather than listed under the profile.
fn profile_view(
    t: &I18n,
    profile: crate::sandbox::Profile,
    answer: &worker::PageAnswer,
    state: SandboxStateView,
) -> SandboxProfileView {
    let (measured, items) = match answer {
        worker::PageAnswer::Measured { report, .. } => {
            let notes = report.notes();
            let items = report
                .protections
                .items()
                .into_iter()
                .map(|(item, present)| {
                    let applicable = item_applicable(profile, item);
                    SandboxItemView {
                        key: item,
                        label_key: item_label(item),
                        icon: item_icon(item),
                        present,
                        applicable,
                        required: Protections::required(item),
                        class: item_class(item, present, applicable),
                        severity: t.tr(item_severity(item)).to_string(),
                        show_severity: applicable && !present,
                        impact: (applicable && !present)
                            .then(|| t.tr(item_impact(item)).to_string()),
                        note: (!applicable).then(|| t.tr("sandbox.media_process_na").to_string()),
                        notes: notes
                            .iter()
                            .filter(|note| note_belongs(note, item))
                            .map(|note| {
                                let key = if profile.runs_helper() {
                                    media_note_label(note)
                                } else {
                                    note_label(note)
                                };
                                t.tr(key).to_string()
                            })
                            .collect(),
                    }
                })
                .collect();
            (true, items)
        }
        worker::PageAnswer::Unavailable(_) => (false, Vec::new()),
    };

    SandboxProfileView {
        id: profile.as_str(),
        title_key: profile_title(profile),
        uses: t.tr(profile_uses(profile)).to_string(),
        icon: profile_icon(profile),
        measured,
        state,
        items,
    }
}

/// The parser profiles' band: documents and images, one band because both install
/// the same protections with the same grants, asserted by `sandbox_probe_test`.
fn documents_profile(
    t: &I18n,
    answer: &worker::PageAnswer,
    inputs: &SandboxInputs,
) -> SandboxProfileView {
    let state = if !inputs.enabled {
        disabled_state(t)
    } else if !inputs.index_enabled {
        // Document extraction has its own switch, on another page: no index, no extraction.
        SandboxStateView {
            label: t.tr("sandbox.state_index_off").to_string(),
            class: "badge-gray",
            reason: None,
            action: Some(SandboxActionView {
                href: "/sysadmin/settings/maintenance/",
                label_key: "sandbox.action_index",
            }),
        }
    } else {
        match answer {
            worker::PageAnswer::Measured {
                host_runs: true, ..
            } => running_state(t),
            worker::PageAnswer::Measured {
                host_runs: false,
                host_reason,
                ..
            } => unavailable_state(t, host_reason.clone().unwrap_or_default()),
            worker::PageAnswer::Unavailable(why) => unavailable_state(t, why.clone()),
        }
    };

    profile_view(t, Profile::Documents, answer, state)
}

/// The media profile's band: the one child that may start the configured helper.
///
/// Its state is its own question: a host can confine it perfectly and the helper
/// still not decode.
fn media_profile(t: &I18n, answer: &worker::PageAnswer, enabled: bool) -> SandboxProfileView {
    let state = if !enabled {
        disabled_state(t)
    } else {
        match answer {
            worker::PageAnswer::Measured {
                report,
                host_runs,
                host_reason,
            } => {
                if report.job == Some(JobVerdict::Failed) {
                    SandboxStateView {
                        label: t.tr("sandbox.state_job_failed").to_string(),
                        class: "badge-red",
                        reason: Some(host_reason.clone().unwrap_or_else(|| report.detail.clone())),
                        action: None,
                    }
                } else if !host_runs {
                    unavailable_state(t, host_reason.clone().unwrap_or_default())
                } else if report.job == Some(JobVerdict::NoHelper) {
                    // A state an administrator chose, not a fault: the fix is the
                    // helper path on the storage page.
                    SandboxStateView {
                        label: t.tr("sandbox.state_no_helper").to_string(),
                        class: "badge-gray",
                        reason: None,
                        action: Some(SandboxActionView {
                            href: "/sysadmin/settings/storage/",
                            label_key: "sandbox.action_storage",
                        }),
                    }
                } else {
                    running_state(t)
                }
            }
            worker::PageAnswer::Unavailable(why) => unavailable_state(t, why.clone()),
        }
    };

    profile_view(t, Profile::Media, answer, state)
}

/// The faces profile's band: the detector, and the feature switch that decides whether
/// it is measured at all.
///
/// Its state is its own question: a host can confine it perfectly and the detector
/// still not run. When people tags are off the band is a state with no rows, because
/// the probe costs a forward pass and a feature nobody enabled should not pay it.
fn faces_profile(
    t: &I18n,
    answer: Option<&worker::PageAnswer>,
    inputs: &SandboxInputs,
) -> SandboxProfileView {
    let state = if !inputs.enabled {
        disabled_state(t)
    } else if !inputs.face_tags_enabled {
        SandboxStateView {
            label: t.tr("sandbox.state_face_tags_off").to_string(),
            class: "badge-gray",
            reason: None,
            action: Some(SandboxActionView {
                href: "/sysadmin/settings/maintenance/",
                label_key: "sandbox.action_face_tags",
            }),
        }
    } else {
        match answer {
            Some(worker::PageAnswer::Measured {
                report,
                host_runs,
                host_reason,
            }) => {
                if report.job == Some(JobVerdict::Failed) {
                    SandboxStateView {
                        label: t.tr("sandbox.state_job_failed").to_string(),
                        class: "badge-red",
                        reason: Some(host_reason.clone().unwrap_or_else(|| report.detail.clone())),
                        action: None,
                    }
                } else if !host_runs {
                    unavailable_state(t, host_reason.clone().unwrap_or_default())
                } else {
                    running_state(t)
                }
            }
            Some(worker::PageAnswer::Unavailable(why)) => unavailable_state(t, why.clone()),
            // The feature switch said on but the caller did not measure: the probe
            // was never asked, and the page must not read as a host verdict.
            None => unavailable_state(
                t,
                "not measured: automatic people tags were not probed".to_string(),
            ),
        }
    };

    // A feature that is off was not measured, so the band carries no rows; the state
    // above says which switch did that.
    let unmeasured;
    let answer = match answer {
        Some(answer) => answer,
        None => {
            unmeasured = worker::PageAnswer::Unavailable(
                "not measured: face_tags.enabled is off".to_string(),
            );
            &unmeasured
        }
    };
    profile_view(t, Profile::Faces, answer, state)
}

/// The OCR profile's band: four models, and the feature switch that decides
/// whether it is measured at all.
///
/// OCR exists to feed the full-text index, so the index switch comes first: a
/// host that never indexes should not pay for a model probe, and enabling OCR
/// without the index does nothing.
fn ocr_profile(
    t: &I18n,
    answer: Option<&worker::PageAnswer>,
    inputs: &SandboxInputs,
) -> SandboxProfileView {
    let state = if !inputs.enabled {
        disabled_state(t)
    } else if !inputs.index_enabled {
        SandboxStateView {
            label: t.tr("sandbox.state_index_off").to_string(),
            class: "badge-gray",
            reason: None,
            action: Some(SandboxActionView {
                href: "/sysadmin/settings/maintenance/",
                label_key: "sandbox.action_index",
            }),
        }
    } else if !inputs.ocr_enabled {
        SandboxStateView {
            label: t.tr("sandbox.state_ocr_off").to_string(),
            class: "badge-gray",
            reason: None,
            action: Some(SandboxActionView {
                href: "/sysadmin/settings/maintenance/",
                label_key: "sandbox.action_ocr",
            }),
        }
    } else {
        match answer {
            Some(worker::PageAnswer::Measured {
                report,
                host_runs,
                host_reason,
            }) => {
                if report.job == Some(JobVerdict::Failed) {
                    SandboxStateView {
                        label: t.tr("sandbox.state_job_failed").to_string(),
                        class: "badge-red",
                        reason: Some(host_reason.clone().unwrap_or_else(|| report.detail.clone())),
                        action: None,
                    }
                } else if !host_runs {
                    unavailable_state(t, host_reason.clone().unwrap_or_default())
                } else {
                    running_state(t)
                }
            }
            Some(worker::PageAnswer::Unavailable(why)) => unavailable_state(t, why.clone()),
            None => unavailable_state(t, "not measured: text OCR was not probed".to_string()),
        }
    };

    let unmeasured;
    let answer = match answer {
        Some(answer) => answer,
        None => {
            unmeasured =
                worker::PageAnswer::Unavailable("not measured: ocr.enabled is off".to_string());
            &unmeasured
        }
    };
    profile_view(t, Profile::Ocr, answer, state)
}

fn running_state(t: &I18n) -> SandboxStateView {
    SandboxStateView {
        label: t.tr("sandbox.state_running").to_string(),
        class: "badge-green",
        reason: None,
        action: None,
    }
}

/// A profile the master switch stopped.
///
/// No reason of its own: the switch's row carries the cost of switching off.
fn disabled_state(t: &I18n) -> SandboxStateView {
    SandboxStateView {
        label: t.tr("sandbox.state_disabled").to_string(),
        class: "badge-gray",
        reason: None,
        action: None,
    }
}

fn unavailable_state(t: &I18n, why: String) -> SandboxStateView {
    SandboxStateView {
        label: t.tr("sandbox.state_unavailable").to_string(),
        class: "badge-red",
        reason: Some(why),
        action: None,
    }
}

/// The raw line one profile printed, or why it printed nothing.
fn report_detail(answer: &worker::PageAnswer) -> String {
    match answer {
        worker::PageAnswer::Measured { report, .. } => report.detail.clone(),
        worker::PageAnswer::Unavailable(why) => why.clone(),
    }
}

/// `badge-*` for one item: red only when a critical one is missing.
fn item_class(item: &str, present: bool, applicable: bool) -> &'static str {
    match (applicable, item, present) {
        (false, _, _) => "badge-gray",
        (_, _, true) => "badge-green",
        (_, "limits" | "files", false) => "badge-red",
        _ => "badge-gray",
    }
}

/// Whether one item is a question at all for one profile: the media profile
/// starts the helper by definition, so its process item cannot exist.
fn item_applicable(profile: Profile, item: &str) -> bool {
    !(profile.runs_helper() && item == "process")
}

/// Which band a profile belongs to, and what it serves.
fn profile_title(profile: Profile) -> &'static str {
    match profile {
        Profile::Media => "sandbox.profile_media",
        Profile::Faces => "sandbox.profile_faces",
        Profile::Ocr => "sandbox.profile_ocr",
        _ => "sandbox.profile_documents",
    }
}

fn profile_uses(profile: Profile) -> &'static str {
    match profile {
        Profile::Media => "sandbox.uses_media",
        Profile::Faces => "sandbox.uses_faces",
        Profile::Ocr => "sandbox.uses_ocr",
        _ => "sandbox.uses_documents",
    }
}

fn profile_icon(profile: Profile) -> &'static str {
    match profile {
        Profile::Media => "camera",
        Profile::Faces => "user",
        Profile::Ocr => "file_text",
        _ => "file_text",
    }
}

/// How much one item is worth, which is what tells an admin where to look first.
///
/// The files layer is critical: it keeps a parser out of the user's data. The
/// network is important: it is how what a parser read would leave. Process is advice.
fn item_severity(item: &str) -> &'static str {
    match item {
        "limits" | "files" => "sandbox.severity_critical",
        "network" => "sandbox.severity_important",
        _ => "sandbox.severity_advisory",
    }
}

/// What one item's absence means, in the terms the operator cares about.
fn item_impact(item: &str) -> &'static str {
    match item {
        "limits" => "sandbox.impact_limits",
        "files" => "sandbox.impact_files",
        "network" => "sandbox.impact_network",
        _ => "sandbox.impact_process",
    }
}

/// The mark beside one protection: a name, since the template owns the SVG.
fn item_icon(item: &str) -> &'static str {
    match item {
        "limits" => "clock",
        "files" => "lock",
        "network" => "share",
        _ => "cog",
    }
}

fn item_label(item: &str) -> &'static str {
    match item {
        "limits" => "sandbox.item_limits",
        "files" => "sandbox.item_files",
        "network" => "sandbox.item_network",
        _ => "sandbox.item_process",
    }
}

/// Which item a residual note belongs beside.
fn note_belongs(note: &str, item: &str) -> bool {
    match note {
        "fork" | "helper" | "media_process" | "token_unrestricted" => item == "process",
        "system_tree" | "writes" | "writes_user" | "metadata" | "ll_gaps" | "helper_libs"
        | "helper_trees" | "container_plain" | "container_no_token" | "container_refused"
        | "lpac_off" => item == "files",
        _ => false,
    }
}

fn note_label(note: &str) -> &'static str {
    match note {
        "fork" => "sandbox.note_fork",
        "helper" => "sandbox.note_helper",
        "system_tree" => "sandbox.note_system_tree",
        "writes" => "sandbox.note_writes",
        "writes_user" => "sandbox.note_writes_user",
        "metadata" => "sandbox.note_metadata",
        "media_process" => "sandbox.note_media_process",
        "helper_libs" => "sandbox.note_helper_libs",
        "helper_trees" => "sandbox.note_helper_trees",
        "container_plain" => "sandbox.note_container_plain",
        "container_no_token" => "sandbox.note_container_no_token",
        "container_refused" => "sandbox.note_container_refused",
        "lpac_off" => "sandbox.note_lpac_off",
        "token_unrestricted" => "sandbox.note_token_unrestricted",
        _ => "sandbox.note_ll_gaps",
    }
}

/// The note key for the media row, where `fork` means something else.
///
/// On the document profile it is a platform concession that leaves the bound on
/// starting programs; on the media profile the fork *is* how the helper is started.
fn media_note_label(note: &str) -> &'static str {
    match note {
        "fork" => "sandbox.note_media_fork",
        other => note_label(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The media row reads `fork` differently: the fork is how the helper is
    /// started, so it gets its own sentence; every other note keeps the shared one.
    #[test]
    fn the_media_row_has_its_own_sentence_for_fork() {
        assert_eq!(media_note_label("fork"), "sandbox.note_media_fork");
        assert_eq!(media_note_label("helper"), note_label("helper"));
        assert_eq!(media_note_label("ll_gaps"), note_label("ll_gaps"));
        assert_eq!(
            media_note_label("something_else"),
            note_label("something_else")
        );
        assert_eq!(note_label("fork"), "sandbox.note_fork");
    }

    /// The notes belong to the item they weaken: each is shown once, under it.
    #[test]
    fn a_note_is_shown_under_the_item_it_weakens() {
        assert!(note_belongs("fork", "process"));
        assert!(note_belongs("helper", "process"));
        assert!(note_belongs("media_process", "process"));
        assert!(note_belongs("system_tree", "files"));
        assert!(note_belongs("writes", "files"));
        assert!(note_belongs("writes_user", "files"));
        assert!(note_belongs("helper_libs", "files"));
        assert!(note_belongs("helper_trees", "files"));
        assert!(note_belongs("container_plain", "files"));
        assert!(note_belongs("container_no_token", "files"));
        assert!(note_belongs("container_refused", "files"));
        assert!(note_belongs("lpac_off", "files"));
        assert!(note_belongs("metadata", "files"));
        assert!(note_belongs("ll_gaps", "files"));
        assert!(!note_belongs("helper", "files"));
        assert!(!note_belongs("system_tree", "process"));
        assert!(!note_belongs("unknown", "process"));
    }

    /// Every note key the report can produce has a label.
    #[test]
    fn every_note_has_a_label() {
        for note in [
            "fork",
            "helper",
            "media_process",
            "system_tree",
            "writes",
            "writes_user",
            "metadata",
            "helper_libs",
            "helper_trees",
            "container_plain",
            "container_no_token",
            "container_refused",
            "lpac_off",
            "ll_gaps",
        ] {
            let label = note_label(note);
            assert_ne!(label, note, "{note} has no label of its own");
            assert!(label.starts_with("sandbox.note_"), "{note} -> {label}");
        }
    }

    /// Each band's state answers its own question: a profile that runs, one the
    /// switch stopped, one whose feature switch is off, one the host cannot run,
    /// and one that failed at its own job.
    #[test]
    fn a_band_state_says_whether_that_profile_runs_and_why_not() {
        let t = I18n::get(Some("en"));
        let every_item = Protections {
            limits: true,
            files: true,
            network: true,
            process: true,
        };
        let inputs = |enabled: bool, index_enabled: bool, face_tags_enabled: bool| SandboxInputs {
            enabled,
            index_enabled,
            face_tags_enabled,
            ocr_enabled: false,
        };
        let documents = |answer: &worker::PageAnswer, inputs: &SandboxInputs| {
            documents_profile(t, answer, inputs).state
        };
        let media =
            |answer: &worker::PageAnswer, enabled: bool| media_profile(t, answer, enabled).state;
        let faces = |answer: Option<&worker::PageAnswer>, inputs: &SandboxInputs| {
            faces_profile(t, answer, inputs).state
        };

        let running = documents(&measured(every_item, true, None), &inputs(true, true, true));
        assert_eq!(running.label, t.tr("sandbox.state_running"));
        assert_eq!(running.class, "badge-green");
        assert!(running.reason.is_none() && running.action.is_none());

        // The switch is its own reason, not repeated under the band: the switch's
        // own row carries the cost.
        let off = documents(
            &measured(every_item, true, None),
            &inputs(false, true, true),
        );
        assert_eq!(off.label, t.tr("sandbox.state_disabled"));
        assert_eq!(off.class, "badge-gray");
        assert!(off.reason.is_none());

        // The feature this profile serves has a switch of its own, on another
        // page: the band says so and points at it.
        let no_index = documents(
            &measured(every_item, true, None),
            &inputs(true, false, true),
        );
        assert_eq!(no_index.label, t.tr("sandbox.state_index_off"));
        assert_eq!(
            no_index.action.as_ref().map(|action| action.href),
            Some("/sysadmin/settings/maintenance/")
        );

        // A host that cannot establish the one required item: the reason is the
        // refusal, not a sentence of the page's own.
        let unbounded = documents(
            &measured(
                Protections::default(),
                false,
                Some("this host could not bound the worker's memory and CPU"),
            ),
            &inputs(true, true, true),
        );
        assert_eq!(unbounded.label, t.tr("sandbox.state_unavailable"));
        assert_eq!(unbounded.class, "badge-red");
        assert_eq!(
            unbounded.reason.as_deref(),
            Some("this host could not bound the worker's memory and CPU")
        );

        // A probe that could not run at all says so rather than blaming an item.
        let unavailable = documents(
            &worker::PageAnswer::Unavailable("no worker binary".to_string()),
            &inputs(true, true, true),
        );
        assert_eq!(unavailable.label, t.tr("sandbox.state_unavailable"));
        assert_eq!(unavailable.reason.as_deref(), Some("no worker binary"));

        // The media profile has a job of its own: a helper that cannot decode is
        // neither "running" nor "the host cannot bound a child".
        let failed = media(
            &media_report(
                every_item,
                Some(crate::sandbox::JobVerdict::Failed),
                false,
                Some("the media profile cannot decode a frame"),
            ),
            true,
        );
        assert_eq!(failed.label, t.tr("sandbox.state_job_failed"));
        assert_eq!(failed.class, "badge-red");
        assert_eq!(
            failed.reason.as_deref(),
            Some("the media profile cannot decode a frame")
        );

        let no_helper = media(
            &media_report(
                every_item,
                Some(crate::sandbox::JobVerdict::NoHelper),
                true,
                None,
            ),
            true,
        );
        assert_eq!(no_helper.label, t.tr("sandbox.state_no_helper"));
        assert_eq!(no_helper.class, "badge-gray");
        assert_eq!(
            no_helper.action.as_ref().map(|action| action.href),
            Some("/sysadmin/settings/storage/")
        );

        let media_off = media(&media_report(every_item, None, true, None), false);
        assert_eq!(media_off.label, t.tr("sandbox.state_disabled"));

        // The faces band has a feature switch of its own, and while it is off the
        // band is a state with no measurement behind it: the detector's probe costs
        // a forward pass, so it is not paid for a feature nobody enabled.
        let face_tags_off = faces(
            None,
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: false,
                ocr_enabled: true,
            },
        );
        assert_eq!(face_tags_off.label, t.tr("sandbox.state_face_tags_off"));
        assert_eq!(face_tags_off.class, "badge-gray");
        assert_eq!(
            face_tags_off.action.as_ref().map(|action| action.href),
            Some("/sysadmin/settings/maintenance/")
        );

        let faces_running = faces(
            Some(&faces_report(every_item, None, true, None)),
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(faces_running.label, t.tr("sandbox.state_running"));

        // A detector that cannot run is the profile's own job failing, not a host
        // that cannot confine it.
        let detector_failed = faces(
            Some(&faces_report(
                every_item,
                Some(crate::sandbox::JobVerdict::Failed),
                false,
                Some("the faces profile cannot run the detector"),
            )),
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(detector_failed.label, t.tr("sandbox.state_job_failed"));
        assert_eq!(detector_failed.class, "badge-red");

        let faces_switch_off = faces(
            None,
            &SandboxInputs {
                enabled: false,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(faces_switch_off.label, t.tr("sandbox.state_disabled"));

        // OCR has two switches in front of it: the index it feeds and its own
        // opt-in. Only both on pays for the model probe.
        let ocr = |answer: Option<&worker::PageAnswer>, inputs: &SandboxInputs| {
            ocr_profile(t, answer, inputs).state
        };
        let ocr_off = ocr(
            None,
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: false,
            },
        );
        assert_eq!(ocr_off.label, t.tr("sandbox.state_ocr_off"));
        assert_eq!(ocr_off.class, "badge-gray");
        assert_eq!(
            ocr_off.action.as_ref().map(|action| action.href),
            Some("/sysadmin/settings/maintenance/")
        );

        let ocr_no_index = ocr(
            None,
            &SandboxInputs {
                enabled: true,
                index_enabled: false,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(ocr_no_index.label, t.tr("sandbox.state_index_off"));
        assert_eq!(
            ocr_no_index.action.as_ref().map(|action| action.href),
            Some("/sysadmin/settings/maintenance/")
        );

        let ocr_running = ocr(
            Some(&ocr_report(every_item, None, true, None)),
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(ocr_running.label, t.tr("sandbox.state_running"));

        let ocr_failed = ocr(
            Some(&ocr_report(
                every_item,
                Some(crate::sandbox::JobVerdict::Failed),
                false,
                Some("the OCR profile cannot run its models"),
            )),
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert_eq!(ocr_failed.label, t.tr("sandbox.state_job_failed"));
        assert_eq!(ocr_failed.class, "badge-red");
    }

    /// A report whose items are `protections`, for the state and item tests.
    fn measured(
        protections: Protections,
        host_runs: bool,
        host_reason: Option<&str>,
    ) -> worker::PageAnswer {
        worker::PageAnswer::Measured {
            report: crate::sandbox::Report {
                profile: Profile::Documents,
                protections,
                job: None,
                detail: "landlock_abi=6".to_string(),
            },
            host_runs,
            host_reason: host_reason.map(|why| why.to_string()),
        }
    }

    /// The same, for the faces profile, whose job verdict is the detector's.
    fn faces_report(
        protections: Protections,
        job: Option<crate::sandbox::JobVerdict>,
        host_runs: bool,
        host_reason: Option<&str>,
    ) -> worker::PageAnswer {
        worker::PageAnswer::Measured {
            report: crate::sandbox::Report {
                profile: Profile::Faces,
                protections,
                job,
                detail: "parse=faces-ok(0)".to_string(),
            },
            host_runs,
            host_reason: host_reason.map(|why| why.to_string()),
        }
    }

    /// The same, for the OCR profile, whose job verdict is the models' probe.
    fn ocr_report(
        protections: Protections,
        job: Option<crate::sandbox::JobVerdict>,
        host_runs: bool,
        host_reason: Option<&str>,
    ) -> worker::PageAnswer {
        worker::PageAnswer::Measured {
            report: crate::sandbox::Report {
                profile: Profile::Ocr,
                protections,
                job,
                detail: "parse=ocr-ok(0)".to_string(),
            },
            host_runs,
            host_reason: host_reason.map(|why| why.to_string()),
        }
    }

    /// The same, for the media profile, whose job verdict is part of its state.
    fn media_report(
        protections: Protections,
        job: Option<crate::sandbox::JobVerdict>,
        host_runs: bool,
        host_reason: Option<&str>,
    ) -> worker::PageAnswer {
        worker::PageAnswer::Measured {
            report: crate::sandbox::Report {
                profile: Profile::Media,
                protections,
                job,
                detail: "parse=media-ok(1)".to_string(),
            },
            host_runs,
            host_reason: host_reason.map(|why| why.to_string()),
        }
    }

    /// The item rows say which task is a requirement, how much a missing one
    /// matters, and what does not apply at all.
    #[test]
    fn an_item_row_marks_the_required_one_and_explains_only_what_is_missing() {
        assert_eq!(Protections::REQUIRED, "limits");
        assert!(Protections::required("limits"));
        for item in ["files", "network", "process"] {
            assert!(!Protections::required(item), "{item} is best-effort");
        }

        assert_eq!(item_class("limits", true, true), "badge-green");
        assert_eq!(item_class("limits", false, true), "badge-red");
        assert_eq!(item_class("files", false, true), "badge-red");
        assert_eq!(item_class("network", false, true), "badge-gray");
        assert_eq!(item_class("process", false, true), "badge-gray");

        // The media profile starts the helper by definition, so its process item
        // is not a gap.
        assert!(item_applicable(Profile::Documents, "process"));
        assert!(item_applicable(Profile::Images, "process"));
        assert!(item_applicable(Profile::Faces, "process"));
        assert!(!item_applicable(Profile::Media, "process"));
        assert!(item_applicable(Profile::Media, "files"));
        assert_eq!(item_class("process", false, false), "badge-gray");

        assert_eq!(item_severity("limits"), "sandbox.severity_critical");
        assert_eq!(item_severity("files"), "sandbox.severity_critical");
        assert_eq!(item_severity("network"), "sandbox.severity_important");
        assert_eq!(item_severity("process"), "sandbox.severity_advisory");
    }

    /// A band's four rows exist exactly when the host answered for it.
    ///
    /// A profile the host refuses is still a *measured* band — the items are how
    /// an admin tells "cannot confine the profile" from "cannot decode".
    #[test]
    fn a_band_has_four_rows_exactly_when_the_host_answered_for_it() {
        let t = I18n::get(Some("en"));
        let every_item = Protections {
            limits: true,
            files: true,
            network: true,
            process: true,
        };

        // Measured, and not running: the rows are the answer, so they stay.
        let refused = media_report(
            every_item,
            Some(crate::sandbox::JobVerdict::Failed),
            false,
            Some("the media profile cannot decode a frame"),
        );
        let band = media_profile(t, &refused, true);
        assert!(band.measured);
        assert_eq!(band.items.len(), 4);
        assert_eq!(
            band.items.iter().map(|item| item.key).collect::<Vec<_>>(),
            ["limits", "files", "network", "process"]
        );

        // Never answered: a state with a reason, and no rows to misread.
        let unmeasured = documents_profile(
            t,
            &worker::PageAnswer::Unavailable("no worker binary".to_string()),
            &SandboxInputs {
                enabled: true,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert!(!unmeasured.measured);
        assert!(unmeasured.items.is_empty());

        // The switch does not change either half: a switched-off profile was still
        // measured, with the switch out of the picture.
        let off = documents_profile(
            t,
            &measured(every_item, true, None),
            &SandboxInputs {
                enabled: false,
                index_enabled: true,
                face_tags_enabled: true,
                ocr_enabled: true,
            },
        );
        assert!(off.measured);
        assert_eq!(off.items.len(), 4);
    }
}
