//! Work Files sub-view: file clipboard offers, shared folders, selected drive mounts, and active
//! or resumable file transfers with explicit consent, resume, cancel, and integrity verification.

use egui::{Frame, Id, Label, Margin, RichText, Shape, Stroke, StrokeKind, Ui, vec2};

use crate::strings::{en, tr, trf};
use crate::theme::{
    self, ERROR, ERROR_CONTAINER, MOON, OK, ON_ERROR_CONTAINER, ON_MOON, ON_SURFACE,
    ON_SURFACE_VARIANT, OUTLINE, OUTLINE_VARIANT, SURFACE_HIGH, SURFACE_LOW, SURFACE_LOWEST, WARN,
    high_contrast, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::widgets::Tone;

use super::model::{
    TransferDirection, TransferOrigin, TransferStatus, WorkFileOfferState, WorkFileTransfer,
    WorkHostState, WorkIntent, WorkSessionPhase,
};
use super::{badge, grant_locked_banner, section_heading, work_button, work_card};

pub const FILES_REFRESH_SHARES_ID: &str = "work-files-refresh-shares";
pub const FILES_REFRESH_DIR_ID: &str = "work-files-refresh-dir";
pub const FILES_UPLOAD_ID: &str = "work-files-upload";
pub const FILES_CLIPBOARD_UPLOAD_ID: &str = "work-files-clipboard-upload";
pub const FILES_LOAD_MORE_ID: &str = "work-files-load-more";

pub fn show(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    if let Some(notice) = work.status_notice.as_deref().filter(|s| !s.is_empty()) {
        ui.add(
            Label::new(
                RichText::new(tr(notice))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE),
            )
            .wrap(),
        );
        ui.add_space(space::M);
    }
    show_offers_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_shared_folders_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_drive_mounts_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_transfers_card(ui, work, tv, intents);
}

fn controls_files(work: &WorkHostState) -> bool {
    work.phase == WorkSessionPhase::Active && work.self_is_controller() && work.grants.can_control()
}

/// Live resume gate shared by clipboard and direct transfers. Clipboard transfers must
/// still hold both the matching directional clipboard grant and the matching files grant.
fn transfer_resume_access(
    work: &WorkHostState,
    transfer: &WorkFileTransfer,
) -> (bool, Option<&'static str>) {
    if !controls_files(work) {
        return (false, None);
    }
    let (allowed, refusal) = match (transfer.origin, transfer.direction) {
        (TransferOrigin::Clipboard, TransferDirection::Upload) => (
            work.grants.can_clipboard_write() && work.grants.can_files_write(),
            en("To send clipboard files, connect with Clipboard write and Files write enabled."),
        ),
        (TransferOrigin::Clipboard, TransferDirection::Download) => (
            work.grants.can_clipboard_read() && work.grants.can_files_read(),
            en("To receive clipboard files, connect with Clipboard read and Files read enabled."),
        ),
        (TransferOrigin::Direct, TransferDirection::Upload) => (
            work.grants.can_files_write(),
            en("Files write grant is required to resume uploads."),
        ),
        (TransferOrigin::Direct, TransferDirection::Download) => (
            work.grants.can_files_read(),
            en("Files read grant is required to resume downloads."),
        ),
    };
    (allowed, (!allowed).then_some(refusal))
}

fn show_offers_card(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("File offers"),
            Some(tr(
                "Files copied or dragged in the workstation require fresh consent per entry before transfer.",
            )),
        );
        ui.add_space(space::S);

        // Explicit local file selection for the workstation clipboard. Never reads the OS
        // clipboard files or filesystem on its own: the user picks a file and both live grants
        // must hold before the upload action is offered.
        let controller = controls_files(work);
        let can_clipboard_upload =
            controller && work.grants.can_clipboard_write() && work.grants.can_files_write();
        let can_accept =
            controller && work.grants.can_clipboard_read() && work.grants.can_files_read();
        if !controller {
            grant_locked_banner(ui, tr("Take control of the workstation to transfer files."));
        }
        if crate::device::HAS_FILES {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                let upload = work_button(
                    ui,
                    Id::unique(FILES_CLIPBOARD_UPLOAD_ID),
                    Some(Icon::Plus),
                    tr("Send file via clipboard"),
                    Tone::Primary,
                    can_clipboard_upload,
                    tv,
                );
                if upload.clicked() && can_clipboard_upload {
                    intents.push(WorkIntent::UploadClipboardFile);
                }
                ui.label(
                    RichText::new(tr("Only the file you choose is sent."))
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );
            });
            if controller && !can_clipboard_upload {
                ui.add_space(space::XS);
                grant_locked_banner(
                    ui,
                    if !work.grants.can_clipboard_write() {
                        tr("Requires Clipboard write grant on the PC.")
                    } else {
                        tr("Uploading files requires the Files write grant on this PC.")
                    },
                );
            }
        } else {
            ui.label(
                RichText::new(tr("This device cannot send files via the clipboard."))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
            );
        }
        ui.add_space(space::S);
        ui.separator();
        ui.add_space(space::S);

        if controller && !work.grants.can_files_read() && !work.grants.can_files_write() {
            grant_locked_banner(
                ui,
                tr("File sharing requires Files read or Files write grants on the PC."),
            );
        }

        if work.file_offers.is_empty() {
            ui.label(
                RichText::new(tr("No pending file offers."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        if controller && !can_accept {
            grant_locked_banner(
                ui,
                if !work.grants.can_clipboard_read() {
                    tr("Requires Clipboard read grant on the PC.")
                } else {
                    tr("Downloading files requires the Files read grant on this PC.")
                },
            );
        }
        for (idx, offer) in work.file_offers.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&offer.name)
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE),
                );
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        format_bytes(offer.size_bytes),
                        if offer.source_label.is_empty() {
                            tr("Workstation clipboard")
                        } else {
                            tr(&offer.source_label)
                        }
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                );
                match &offer.state {
                    WorkFileOfferState::Accepted => {
                        badge(ui, tr("Accepted"), *OK, *ON_MOON);
                    }
                    WorkFileOfferState::Negotiating => {
                        badge(ui, tr("Negotiating…"), *MOON, *ON_MOON);
                    }
                    WorkFileOfferState::Pending => {
                        if offer.accepted {
                            badge(ui, tr("Accepted"), *OK, *ON_MOON);
                        } else {
                            let accept = work_button(
                                ui,
                                Id::unique(("work-files-accept-offer", offer.offer_id)),
                                Some(Icon::Download),
                                tr("Accept"),
                                Tone::Primary,
                                can_accept,
                                tv,
                            );
                            if accept.clicked() && can_accept {
                                intents.push(WorkIntent::AcceptFileOffer {
                                    offer_id: offer.offer_id,
                                });
                            }
                            let decline = work_button(
                                ui,
                                Id::unique(("work-files-decline-offer", offer.offer_id)),
                                Some(Icon::Close),
                                tr("Decline"),
                                Tone::Quiet,
                                true,
                                tv,
                            );
                            if decline.clicked() {
                                intents.push(WorkIntent::DeclineFileOffer {
                                    offer_id: offer.offer_id,
                                });
                            }
                        }
                    }
                    WorkFileOfferState::Failed(err) => {
                        badge(
                            ui,
                            tr("Negotiation failed"),
                            *ERROR_CONTAINER,
                            *ON_ERROR_CONTAINER,
                        );
                        if !err.is_empty() {
                            ui.label(
                                RichText::new(tr(err))
                                    .font(regular(text::CAPTION))
                                    .color(*ERROR),
                            );
                        }
                        let retry = work_button(
                            ui,
                            Id::unique(("work-files-accept-offer", offer.offer_id)),
                            Some(Icon::Refresh),
                            tr("Retry"),
                            Tone::Primary,
                            can_accept,
                            tv,
                        );
                        if retry.clicked() && can_accept {
                            intents.push(WorkIntent::AcceptFileOffer {
                                offer_id: offer.offer_id,
                            });
                        }
                        let decline = work_button(
                            ui,
                            Id::unique(("work-files-decline-offer", offer.offer_id)),
                            Some(Icon::Close),
                            tr("Decline"),
                            Tone::Quiet,
                            true,
                            tv,
                        );
                        if decline.clicked() {
                            intents.push(WorkIntent::DeclineFileOffer {
                                offer_id: offer.offer_id,
                            });
                        }
                    }
                }
            });
        }
    });
}

fn show_shared_folders_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Shared folders"),
            Some(tr(
                "Browse approved host folders by opaque ID, download files, or upload via picker or drag-and-drop.",
            )),
        );
        ui.add_space(space::S);

        let can_read = controls_files(work) && work.grants.can_files_read();
        let can_write = controls_files(work) && work.grants.can_files_write();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let refresh = work_button(
                ui,
                Id::unique(FILES_REFRESH_SHARES_ID),
                Some(Icon::Refresh),
                tr("Refresh"),
                Tone::Quiet,
                can_read || can_write,
                tv,
            );
            if refresh.clicked() && (can_read || can_write) {
                intents.push(WorkIntent::RefreshSharedFolders);
            }
            if can_write {
                ui.label(
                    RichText::new(tr("Drag and drop files onto a Work window to upload."))
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );
            }
        });
        ui.add_space(space::S);

        if work.shared_folders.is_empty() {
            ui.label(
                RichText::new(tr("No shared folders configured for this device."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        for (idx, folder) in work.shared_folders.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::XS);
                ui.separator();
                ui.add_space(space::XS);
            }
            let is_open =
                work.file_browser.active_share_id == Some(folder.share_id) && folder.share_id != 0;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&folder.name)
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE),
                );
                badge(
                    ui,
                    if folder.read_only {
                        tr("Read-only")
                    } else {
                        tr("Read & write")
                    },
                    *SURFACE_HIGH,
                    *ON_SURFACE_VARIANT,
                );
                if folder.mounted {
                    badge(ui, tr("Mounted"), *OK, *ON_MOON);
                }
                if can_read {
                    let browse = work_button(
                        ui,
                        Id::unique(("work-files-browse-folder", folder.id.as_str())),
                        Some(Icon::Folder),
                        if is_open {
                            tr("Browsing")
                        } else {
                            tr("Browse")
                        },
                        if is_open { Tone::Selected } else { Tone::Quiet },
                        true,
                        tv,
                    );
                    if browse.clicked() {
                        intents.push(WorkIntent::BrowseSharedFolder {
                            folder_id: folder.id.clone(),
                        });
                    }
                }
                // H7: direct Upload entry point on writable shares so write-only shares work without read-list permission.
                if can_write && !folder.read_only && folder.share_id != 0 {
                    let upload = work_button(
                        ui,
                        Id::unique(("work-files-upload-share", folder.share_id)),
                        Some(Icon::Plus),
                        tr("Upload"),
                        if !can_read {
                            Tone::Primary
                        } else {
                            Tone::Quiet
                        },
                        true,
                        tv,
                    );
                    if upload.clicked() {
                        intents.push(WorkIntent::UploadFilesToShare {
                            share_id: folder.share_id,
                            parent_entry: None,
                        });
                    }
                }
            });
        }

        if let Some(share_id) = work.file_browser.active_share_id {
            ui.add_space(space::M);
            show_folder_browser_panel(ui, work, share_id, can_read, can_write, tv, intents);
        }
    });
}

fn show_folder_browser_panel(
    ui: &mut Ui,
    work: &WorkHostState,
    share_id: u64,
    can_read: bool,
    can_write: bool,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    let browser = &work.file_browser;
    let current_parent = browser.current_parent_entry();
    let can_upload_here = can_write && !browser.active_share_read_only;
    let can_download_here = can_read && work.capabilities.files_download;

    let place = ui.painter().add(Shape::Noop);
    let rect = Frame::new()
        .inner_margin(Margin::symmetric(space::M as i8, space::S as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(0.0));

            // Breadcrumb navigation + folder actions
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::XS, space::XS);
                let root_label = if browser.active_share_name.is_empty() {
                    tr("Shared folder")
                } else {
                    browser.active_share_name.as_str()
                };
                let at_root = browser.breadcrumbs.is_empty();
                let root_btn = work_button(
                    ui,
                    Id::unique(("work-files-crumb-root", share_id)),
                    Some(Icon::Folder),
                    root_label,
                    if at_root { Tone::Selected } else { Tone::Quiet },
                    can_read,
                    tv,
                );
                if root_btn.clicked() && can_read {
                    intents.push(WorkIntent::BrowseDirectory {
                        share_id,
                        parent_entry: None,
                        cursor: None,
                    });
                }

                for (idx, crumb) in browser.breadcrumbs.iter().enumerate() {
                    ui.label(
                        RichText::new("/")
                            .font(semibold(text::LABEL))
                            .color(*ON_SURFACE_VARIANT),
                    );
                    let is_last = idx + 1 == browser.breadcrumbs.len();
                    let crumb_btn = work_button(
                        ui,
                        Id::unique(("work-files-crumb", share_id, idx)),
                        None,
                        &crumb.label,
                        if is_last { Tone::Selected } else { Tone::Quiet },
                        can_read,
                        tv,
                    );
                    if crumb_btn.clicked() && can_read {
                        intents.push(WorkIntent::BrowseDirectory {
                            share_id,
                            parent_entry: crumb.entry_id,
                            cursor: None,
                        });
                    }
                }

                if browser.active_share_read_only {
                    badge(ui, tr("Read-only"), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                }
            });

            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                let upload_btn = work_button(
                    ui,
                    Id::unique(FILES_UPLOAD_ID),
                    Some(Icon::Plus),
                    tr("Upload"),
                    Tone::Primary,
                    can_upload_here,
                    tv,
                );
                if upload_btn.clicked() && can_upload_here {
                    intents.push(WorkIntent::UploadFilesToShare {
                        share_id,
                        parent_entry: current_parent,
                    });
                }

                let refresh_dir = work_button(
                    ui,
                    Id::unique(FILES_REFRESH_DIR_ID),
                    Some(Icon::Refresh),
                    tr("Refresh"),
                    Tone::Quiet,
                    can_read,
                    tv,
                );
                if refresh_dir.clicked() && can_read {
                    intents.push(WorkIntent::BrowseDirectory {
                        share_id,
                        parent_entry: current_parent,
                        cursor: None,
                    });
                }

                if browser.loading {
                    badge(ui, tr("Loading…"), *MOON, *ON_MOON);
                }
            });

            if let Some(err) = browser.error.as_deref().filter(|s| !s.is_empty()) {
                ui.add_space(space::S);
                ui.add(
                    Label::new(
                        RichText::new(tr(err))
                            .font(regular(text::LABEL))
                            .color(*ERROR),
                    )
                    .wrap(),
                );
            }

            ui.add_space(space::S);
            ui.separator();
            ui.add_space(space::S);

            if browser.entries.is_empty() && !browser.loading {
                ui.label(
                    RichText::new(tr("This folder is empty."))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                );
            } else {
                for (idx, entry) in browser.entries.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(space::XS);
                        ui.separator();
                        ui.add_space(space::XS);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                        ui.label(
                            RichText::new(&entry.name)
                                .font(semibold(text::LABEL))
                                .color(*ON_SURFACE),
                        );
                        if entry.is_dir {
                            badge(ui, tr("Folder"), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                            if !entry.modified_label.is_empty() {
                                ui.label(
                                    RichText::new(&entry.modified_label)
                                        .font(regular(text::CAPTION))
                                        .color(*ON_SURFACE_VARIANT),
                                );
                            }
                            let open_btn = work_button(
                                ui,
                                Id::unique(("work-files-open-dir", entry.entry_id)),
                                Some(Icon::Folder),
                                tr("Open"),
                                Tone::Quiet,
                                can_read,
                                tv,
                            );
                            if open_btn.clicked() && can_read {
                                intents.push(WorkIntent::BrowseDirectory {
                                    share_id,
                                    parent_entry: Some(entry.entry_id),
                                    cursor: None,
                                });
                            }
                        } else {
                            let meta = if entry.modified_label.is_empty() {
                                format_bytes(entry.size_bytes)
                            } else {
                                format!(
                                    "{} · {}",
                                    format_bytes(entry.size_bytes),
                                    entry.modified_label
                                )
                            };
                            ui.label(
                                RichText::new(meta)
                                    .font(regular(text::CAPTION))
                                    .color(*ON_SURFACE_VARIANT),
                            );
                            let dl_btn = work_button(
                                ui,
                                Id::unique(("work-files-download", entry.entry_id)),
                                Some(Icon::Download),
                                tr("Download"),
                                Tone::Primary,
                                can_download_here,
                                tv,
                            );
                            if dl_btn.clicked() && can_download_here {
                                intents.push(WorkIntent::DownloadSharedFile {
                                    share_id,
                                    entry_id: entry.entry_id,
                                    name: entry.name.clone(),
                                });
                            }
                        }
                    });
                }
            }

            if let Some(cursor) = browser.next_cursor.as_deref().filter(|s| !s.is_empty()) {
                ui.add_space(space::S);
                let more = work_button(
                    ui,
                    Id::unique(FILES_LOAD_MORE_ID),
                    Some(Icon::Down),
                    &trf(
                        "Load more ({} shown)",
                        &[&browser.entries.len().to_string()],
                    ),
                    Tone::Quiet,
                    can_read && !browser.loading,
                    tv,
                );
                if more.clicked() && can_read && !browser.loading {
                    intents.push(WorkIntent::BrowseDirectory {
                        share_id,
                        parent_entry: current_parent,
                        cursor: Some(cursor.to_owned()),
                    });
                }
            }
        })
        .response
        .rect;

    let (fill, rim, stroke_w) = if high_contrast() {
        (*SURFACE_LOWEST, *OUTLINE, 1.5)
    } else {
        (*SURFACE_LOW, *OUTLINE_VARIANT, 1.0)
    };
    ui.painter().set(
        place,
        Shape::Vec(vec![
            Shape::rect_filled(rect, f32::from(theme::radius::CONTROL), fill),
            Shape::rect_stroke(
                rect,
                f32::from(theme::radius::CONTROL),
                Stroke::new(stroke_w, rim),
                StrokeKind::Inside,
            ),
        ]),
    );
}

fn show_drive_mounts_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Selected drive mounts"),
            Some(tr(
                "Mount only explicitly selected local drives into the workstation. Never resumes into another device’s share after handoff.",
            )),
        );
        ui.add_space(space::S);

        let can_mount = work.grants.can_mount() && work.capabilities.drive_mounts;
        if !work.capabilities.drive_mounts {
            badge(
                ui,
                tr("Unavailable on host"),
                *SURFACE_HIGH,
                *ON_SURFACE_VARIANT,
            );
            ui.add_space(space::XS);
            ui.add(
                Label::new(
                    RichText::new(tr(
                        "Selected drive mounting is not yet supported by this host.",
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
            if work.drive_mounts.is_empty() {
                return;
            }
            ui.add_space(space::S);
        } else if !work.grants.can_mount() {
            grant_locked_banner(ui, tr("Drive mounts require the Mounts grant on the PC."));
            if work.drive_mounts.is_empty() {
                return;
            }
            ui.add_space(space::S);
        }

        if work.drive_mounts.is_empty() {
            ui.label(
                RichText::new(tr("No local drives selected for mounting."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        for (idx, mount) in work.drive_mounts.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::XS);
                ui.separator();
                ui.add_space(space::XS);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&mount.label)
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE),
                );
                if mount.read_only {
                    badge(ui, tr("Read-only"), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                }
                if mount.mounted {
                    badge(ui, tr("Mounted"), *OK, *ON_MOON);
                }
                let btn = work_button(
                    ui,
                    Id::unique(("work-files-toggle-mount", mount.id.as_str())),
                    Some(Icon::Folder),
                    if mount.mounted {
                        tr("Unmount")
                    } else {
                        tr("Mount")
                    },
                    if mount.mounted {
                        Tone::Quiet
                    } else {
                        Tone::Primary
                    },
                    can_mount,
                    tv,
                );
                if btn.clicked() && can_mount {
                    intents.push(WorkIntent::ToggleDriveMount {
                        mount_id: mount.id.clone(),
                        mount: !mount.mounted,
                    });
                }
            });
        }
    });
}

fn show_transfers_card(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Active and resumable transfers"),
            Some(tr(
                "Resuming rechecks access, file identity, destination, and offset. Integrity is verified before finalizing.",
            )),
        );
        ui.add_space(space::S);

        if work.transfers.is_empty() {
            ui.label(
                RichText::new(tr("No active or resumable transfers."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        for (idx, transfer) in work.transfers.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
            }
            let dir_label = match transfer.direction {
                TransferDirection::Upload => tr("Upload"),
                TransferDirection::Download => tr("Download"),
            };
            let (status_label, status_bg, status_fg) = match transfer.status {
                TransferStatus::AwaitingConsent => (tr("Awaiting consent"), *WARN, *ON_MOON),
                TransferStatus::InProgress => (tr("In progress"), *MOON, *ON_MOON),
                TransferStatus::PausedResumable => {
                    (tr("Paused · resumable"), *SURFACE_HIGH, *ON_SURFACE)
                }
                TransferStatus::VerifyingIntegrity => (tr("Verifying integrity"), *MOON, *ON_MOON),
                TransferStatus::CompletedVerified => (tr("Completed · verified"), *OK, *ON_MOON),
                TransferStatus::FailedIntegrity => (
                    tr("Integrity failed"),
                    *ERROR_CONTAINER,
                    *ON_ERROR_CONTAINER,
                ),
                TransferStatus::FailedPublication => {
                    (tr("Upload failed"), *ERROR_CONTAINER, *ON_ERROR_CONTAINER)
                }
                TransferStatus::Cancelled => (tr("Cancelled"), *SURFACE_HIGH, *ON_SURFACE_VARIANT),
            };

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&transfer.name)
                        .font(semibold(text::CARD_TITLE))
                        .color(*ON_SURFACE),
                );
                badge(ui, dir_label, *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                badge(ui, status_label, status_bg, status_fg);
                if transfer.integrity_verified {
                    badge(ui, tr("Integrity verified"), *OK, *ON_MOON);
                }
            });

            let progress = if transfer.bytes_total == 0 {
                0.0
            } else {
                (transfer.bytes_done as f32 / transfer.bytes_total as f32).clamp(0.0, 1.0)
            };
            ui.add_space(space::XS);
            let progress_label = format!(
                "{} / {} · {:.0}%",
                format_bytes(transfer.bytes_done),
                format_bytes(transfer.bytes_total),
                progress * 100.0
            );
            transfer_progress_bar(ui, progress, &progress_label);

            if let Some(detail) = transfer.detail.as_deref().filter(|s| !s.is_empty()) {
                ui.add_space(space::XS);
                ui.add(
                    Label::new(
                        RichText::new(tr(detail))
                            .font(regular(text::CAPTION))
                            .color(*ON_SURFACE_VARIANT),
                    )
                    .wrap(),
                );
            }

            let (direction_granted, resume_refusal) = transfer_resume_access(work, transfer);
            let pausable = transfer.status == TransferStatus::InProgress;
            let resumable = matches!(
                transfer.status,
                TransferStatus::AwaitingConsent | TransferStatus::PausedResumable
            );
            if resumable && let Some(refusal) = resume_refusal {
                ui.add_space(space::XS);
                grant_locked_banner(ui, tr(refusal));
            }
            let cancellable = matches!(
                transfer.status,
                TransferStatus::AwaitingConsent
                    | TransferStatus::InProgress
                    | TransferStatus::PausedResumable
                    | TransferStatus::VerifyingIntegrity
            );

            if pausable || resumable || cancellable {
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                    if pausable {
                        let pause_btn = work_button(
                            ui,
                            Id::unique(("work-files-pause", transfer.transfer_id)),
                            Some(Icon::Stop),
                            tr("Pause"),
                            Tone::Quiet,
                            true,
                            tv,
                        );
                        if pause_btn.clicked() {
                            intents.push(WorkIntent::PauseTransfer {
                                transfer_id: transfer.transfer_id,
                            });
                        }
                    }
                    if resumable {
                        let label = if transfer.requires_fresh_consent
                            || transfer.status == TransferStatus::AwaitingConsent
                        {
                            tr("Consent & resume")
                        } else {
                            tr("Resume")
                        };
                        let resume_btn = work_button(
                            ui,
                            Id::unique(("work-files-resume", transfer.transfer_id)),
                            Some(Icon::Play),
                            label,
                            Tone::Primary,
                            direction_granted,
                            tv,
                        );
                        if resume_btn.clicked() && direction_granted {
                            intents.push(WorkIntent::ResumeTransfer {
                                transfer_id: transfer.transfer_id,
                            });
                        }
                    }
                    if cancellable {
                        let cancel_btn = work_button(
                            ui,
                            Id::unique(("work-files-cancel", transfer.transfer_id)),
                            Some(Icon::Close),
                            tr("Cancel"),
                            Tone::Danger,
                            true,
                            tv,
                        );
                        if cancel_btn.clicked() {
                            intents.push(WorkIntent::CancelTransfer {
                                transfer_id: transfer.transfer_id,
                            });
                        }
                    }
                });
            }
        }
    });
}

/// V2: High-contrast transfer progress bar (`>= 3.0:1` fill-vs-track across Night, Day, OLED,
/// and High Contrast) with separate high-contrast progress text so ink never straddles the fill edge.
pub(crate) fn transfer_progress_bar_colors() -> (egui::Color32, egui::Color32, egui::Color32) {
    let track = *SURFACE_LOWEST;
    let fill = if high_contrast() { *ON_SURFACE } else { *MOON };
    let border = if high_contrast() {
        *OUTLINE
    } else {
        *OUTLINE_VARIANT
    };
    (track, fill, border)
}

fn transfer_progress_bar(ui: &mut Ui, progress: f32, label: &str) {
    let progress = progress.clamp(0.0, 1.0);
    let (track, fill, border) = transfer_progress_bar_colors();
    let width = ui.available_width().max(160.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 12.0), egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, label));
    let radius = 6.0;
    ui.painter().rect_filled(rect, radius, track);
    let fill_w = (rect.width() * progress).round();
    if fill_w > 0.0 {
        let fill_rect = egui::Rect::from_min_size(
            rect.min,
            vec2(fill_w.max(4.0).min(rect.width()), rect.height()),
        );
        ui.painter().rect_filled(fill_rect, radius, fill);
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(if high_contrast() { 1.5 } else { 1.0 }, border),
        StrokeKind::Inside,
    );
    ui.add_space(space::XS);
    ui.label(
        RichText::new(label)
            .font(semibold(text::CAPTION))
            .color(*ON_SURFACE),
    );
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
