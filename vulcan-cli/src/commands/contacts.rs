//! `vulcan contact import-vcf|export-vcf|validate|query`: contact notes and
//! vCard interchange over `vulcan_app::contacts`.

use std::io::Read as _;

use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{
    warn_auto_commit_if_needed, Cli, CliError, ContactCommand, ContactConflictArg,
    ContactExportAvatarsArg, ContactFormatArg, ContactImportAvatarsArg, OutputFormat,
};
use vulcan_app::contacts::{
    export_contacts, import_contacts, query_contacts, validate_contacts, ContactConflictPolicy,
    ContactExportAvatars, ContactExportRequest, ContactImportAction, ContactImportReport,
    ContactImportRequest, ContactImportSource, ContactSelection,
};
use vulcan_core::contacts::{ContactAvatarPolicy, ContactNoteFormat};
use vulcan_core::VaultPaths;

fn selection(cli: &Cli, query: Option<&String>, query_json: Option<&String>) -> ContactSelection {
    ContactSelection {
        query: query.cloned(),
        query_json: query_json.cloned(),
        permission_profile: cli.permissions.clone(),
    }
}

/// Handle the contact-note subcommands; `None` for the source lookups.
#[allow(clippy::too_many_lines)]
pub(crate) fn handle_contact_note_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &ContactCommand,
) -> Option<Result<(), CliError>> {
    let config = || vulcan_core::load_vault_config(paths).config.contacts;
    Some(match command {
        ContactCommand::ImportVcf {
            files,
            format,
            avatars,
            on_conflict,
            no_update,
            accept_loss,
            dry_run,
            no_commit,
        } => (|| {
            let mut sources = Vec::new();
            for file in files {
                let text = if file.as_os_str() == "-" {
                    let mut text = String::new();
                    std::io::stdin()
                        .read_to_string(&mut text)
                        .map_err(CliError::operation)?;
                    text
                } else {
                    std::fs::read_to_string(file).map_err(|error| {
                        CliError::operation(format!("cannot read `{}`: {error}", file.display()))
                    })?
                };
                sources.push(ContactImportSource {
                    label: file.display().to_string(),
                    text,
                });
            }
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let navigation_before =
                crate::commands::navigation::navigation_before_changes(paths, *dry_run);
            let report = import_contacts(
                paths,
                &config(),
                &ContactImportRequest {
                    sources,
                    format: format.map(|format| match format {
                        ContactFormatArg::Native => ContactNoteFormat::Native,
                        ContactFormatArg::VcfContacts => ContactNoteFormat::VcfContacts,
                    }),
                    avatars: avatars.map(|avatars| match avatars {
                        ContactImportAvatarsArg::Extract => ContactAvatarPolicy::Extract,
                        ContactImportAvatarsArg::Keep => ContactAvatarPolicy::Keep,
                        ContactImportAvatarsArg::Omit => ContactAvatarPolicy::Omit,
                    }),
                    on_conflict: match on_conflict {
                        ContactConflictArg::Suffix => ContactConflictPolicy::Suffix,
                        ContactConflictArg::Skip => ContactConflictPolicy::Skip,
                        ContactConflictArg::Fail => ContactConflictPolicy::Fail,
                    },
                    no_update: *no_update,
                    accept_loss: *accept_loss,
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
            )
            .map_err(CliError::operation)?;
            if !dry_run {
                crate::commands::refactor::finish_mutation(
                    cli,
                    paths,
                    &auto_commit,
                    "contact-import",
                    &report.written,
                    navigation_before,
                )?;
            }
            print_import_report(cli.output, &report)
        })(),
        ContactCommand::ExportVcf {
            query,
            query_json,
            to,
            avatars,
        } => (|| {
            let report = export_contacts(
                paths,
                &config(),
                &ContactExportRequest {
                    selection: selection(cli, query.as_ref(), query_json.as_ref()),
                    avatars: match avatars {
                        ContactExportAvatarsArg::Embed => ContactExportAvatars::Embed,
                        ContactExportAvatarsArg::Omit => ContactExportAvatars::Omit,
                    },
                },
            )
            .map_err(CliError::operation)?;
            if let Some(to) = to {
                std::fs::write(to, &report.vcf).map_err(|error| {
                    CliError::operation(format!("cannot write `{}`: {error}", to.display()))
                })?;
            }
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            for item in &report.contacts {
                for loss in &item.losses {
                    eprintln!(
                        "warning: {}: {}: {}",
                        item.path, loss.property, loss.message
                    );
                }
            }
            match to {
                Some(to) => println!(
                    "Exported {} contact(s) to {}",
                    report.contacts.len(),
                    to.display()
                ),
                None => print!("{}", report.vcf),
            }
            Ok(())
        })(),
        ContactCommand::Validate {
            query,
            query_json,
            fail_on_issues,
        } => (|| {
            let report = validate_contacts(
                paths,
                &config(),
                &selection(cli, query.as_ref(), query_json.as_ref()),
            )
            .map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                print_json(&report)?;
            } else {
                for note in &report.notes {
                    println!("{}", note.path);
                    for issue in &note.issues {
                        let key = issue
                            .key
                            .as_deref()
                            .map_or_default(|key| format!(" [{key}]"));
                        println!(
                            "  {} {}{key}: {}",
                            issue.severity, issue.code, issue.message
                        );
                    }
                }
                println!(
                    "{} contact(s), {} error(s), {} warning(s)",
                    report.contacts, report.errors, report.warnings
                );
            }
            if *fail_on_issues && report.errors > 0 {
                return Err(CliError::issues("contact validation found errors"));
            }
            Ok(())
        })(),
        ContactCommand::Query { query, query_json } => (|| {
            let report = query_contacts(
                paths,
                &config(),
                &selection(cli, query.as_ref(), query_json.as_ref()),
            )
            .map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            if report.contacts.is_empty() {
                println!("No contact notes.");
            }
            for contact in &report.contacts {
                let record = &contact.record;
                let mut details = Vec::new();
                if let Some(email) = record.emails.first() {
                    details.push(email.value.clone());
                }
                if let Some(phone) = record.phones.first() {
                    details.push(phone.value.clone());
                }
                if let Some(organization) = record.organization.first() {
                    details.push(organization.clone());
                }
                println!(
                    "{}\t{}\t{}",
                    contact.path,
                    contact.name.as_deref().unwrap_or("(unnamed)"),
                    details.join(", ")
                );
            }
            Ok(())
        })(),
        ContactCommand::Search { .. } | ContactCommand::Show { .. } => return None,
    })
}

fn print_import_report(output: OutputFormat, report: &ContactImportReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    for diagnostic in &report.diagnostics {
        println!(
            "{}:{}: {}",
            diagnostic.source, diagnostic.line, diagnostic.message
        );
    }
    for card in &report.cards {
        let verb = match (card.action, report.dry_run) {
            (ContactImportAction::Create, true) => "would create",
            (ContactImportAction::Create, false) => "created",
            (ContactImportAction::Update, true) => "would update",
            (ContactImportAction::Update, false) => "updated",
            (ContactImportAction::Unchanged, _) => "unchanged",
            (ContactImportAction::Skip, _) => "skipped",
        };
        let name = card.name.as_deref().unwrap_or("(unnamed)");
        match &card.path {
            Some(path) => println!("{verb} {path} ({name})"),
            None => println!("{verb} {}:{} ({name})", card.source, card.line),
        }
        if let Some(reason) = &card.reason {
            println!("  {reason}");
        }
        if let Some(matched_by) = card.matched_by {
            println!("  matched by {matched_by}");
        }
        if let Some(avatar) = &card.avatar {
            println!("  avatar {avatar}");
        }
        for loss in &card.losses {
            println!("  loss {}: {}", loss.property, loss.message);
        }
        for warning in &card.warnings {
            println!("  warning: {warning}");
        }
    }
    let summary = &report.summary;
    println!(
        "{} card(s): {} created, {} updated, {} unchanged, {} skipped, {} lossy",
        summary.cards,
        summary.created,
        summary.updated,
        summary.unchanged,
        summary.skipped,
        summary.lossy
    );
    Ok(())
}
