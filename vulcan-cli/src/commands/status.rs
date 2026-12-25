use crate::output::print_json;
use crate::{AnsiPalette, CliError, OutputFormat};
use vulcan_app::browse::{build_vault_status_report, VaultStatusReport};
use vulcan_core::VaultPaths;

pub(crate) fn run_status_command(paths: &VaultPaths) -> Result<VaultStatusReport, CliError> {
    build_vault_status_report(paths).map_err(CliError::operation)
}

pub(crate) fn print_status_report(
    output: OutputFormat,
    report: &VaultStatusReport,
    use_color: bool,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let palette = AnsiPalette::new(use_color);
            println!("Vault:      {}", report.vault_root);
            let mut counts = format!(
                "Notes:      {}  attachments: {}",
                report.note_count, report.attachment_count
            );
            if report.canvas_count > 0 {
                counts.push_str("  canvases: ");
                counts.push_str(&report.canvas_count.to_string());
            }
            if report.excalidraw_count > 0 {
                counts.push_str("  drawings: ");
                counts.push_str(&report.excalidraw_count.to_string());
            }
            println!("{counts}");
            println!("Cache:      {}", format_bytes(report.cache_bytes));
            if let Some(last_scan) = &report.last_scan {
                println!("Last scan:  {last_scan}");
            } else {
                println!("Last scan:  {}", palette.dim("never"));
            }
            if let Some(confidence) = &report.graph_confidence {
                println!(
                    "Confidence: {} EXTRACTED, {} INFERRED, {} AMBIGUOUS",
                    confidence.extracted, confidence.inferred, confidence.ambiguous
                );
            }
            if let Some(branch) = &report.git_branch {
                let dirty_flag = if report.git_dirty {
                    format!(
                        " {}",
                        palette.yellow(&format!(
                            "(dirty: {} staged, {} unstaged, {} untracked)",
                            report.git_staged, report.git_unstaged, report.git_untracked
                        ))
                    )
                } else {
                    format!(" {}", palette.green("(clean)"))
                };
                println!("Git:        {branch}{dirty_flag}");
                if let (Some(root), Some(prefix)) =
                    (&report.git_repository_root, &report.git_vault_prefix)
                {
                    println!(
                        "Repository: {root} {}",
                        palette.dim(&format!("(vault at {prefix}/; git counts are vault-only)"))
                    );
                }
            } else {
                println!("Git:        {}", palette.dim("not a git repository"));
            }
            if let Some(config) = &report.mkdocs_config {
                println!("MkDocs:     {config}");
            }
            if report.config_parse_failures > 0 {
                println!(
                    "Config:     {} (see `vulcan doctor`)",
                    palette.red(&format!(
                        "{} file{} did not parse; its settings are not applied",
                        report.config_parse_failures,
                        if report.config_parse_failures == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                );
            } else if report.config_diagnostics > 0 {
                println!(
                    "Config:     {} (see `vulcan doctor`)",
                    palette.yellow(&format!(
                        "{} warning{}",
                        report.config_diagnostics,
                        if report.config_diagnostics == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                );
            }
            for hint in &report.layout_hints {
                println!("{} {hint}", palette.yellow("hint:"));
            }
            Ok(())
        }
    }
}

/// Bytes as `78.5 MiB`, exact below one KiB.
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    #[allow(clippy::cast_precision_loss)] // display only
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    #[test]
    fn byte_counts_read_in_binary_units() {
        assert_eq!(super::format_bytes(512), "512 bytes");
        assert_eq!(super::format_bytes(4096), "4.0 KiB");
        assert_eq!(super::format_bytes(82_264_064), "78.5 MiB");
    }
}
