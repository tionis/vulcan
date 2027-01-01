pub(crate) mod agent;
pub(crate) mod artifact;
pub(crate) mod assets;
pub(crate) mod bases;
pub(crate) mod bindings;
pub(crate) mod browse;
pub(crate) mod cache;
pub(crate) mod calendar;
pub(crate) mod canvas;
pub(crate) mod completions;
pub(crate) mod config;
pub(crate) mod contacts;
pub(crate) mod daemon;
pub(crate) mod daemon_apply;
pub(crate) mod data_template;
pub(crate) mod dataview;
pub(crate) mod device;
pub(crate) mod devices;
pub(crate) mod docs;
pub(crate) mod edit;
pub(crate) mod editor;
pub(crate) mod enroll;
pub(crate) mod graph;
pub(crate) mod hedgedoc;
pub(crate) mod hub;
pub(crate) mod hub_asks;
pub(crate) mod hub_channel;
pub(crate) mod inbox;
pub(crate) mod index;
pub(crate) mod integration;
pub(crate) mod kanban;
pub(crate) mod lifecycle;
pub(crate) mod lint;
pub(crate) mod mcp_remote;
pub(crate) mod mdbase;
pub(crate) mod metabind;
pub(crate) mod navigation;
pub(crate) mod note;
pub(crate) mod notify;
pub(crate) mod numerals;
pub(crate) mod open;
pub(crate) mod outline_report;
pub(crate) mod periodic;
pub(crate) mod plugin;
pub(crate) mod query;
pub(crate) mod refactor;
pub(crate) mod render;
pub(crate) mod runtime;
pub(crate) mod schedule;
pub(crate) mod skill;
pub(crate) mod status;
pub(crate) mod sync;
pub(crate) mod task_hub;
pub(crate) mod tasks;
pub(crate) mod template;
pub(crate) mod textbundle;
pub(crate) mod tool;
pub(crate) mod tool_init;
pub(crate) mod update;
pub(crate) mod vault;
#[cfg(feature = "vectors")]
pub(crate) mod vectors;
pub(crate) mod wb;
pub(crate) mod wiki_package;

#[cfg(not(feature = "vectors"))]
pub(crate) mod vectors {
    use vulcan_core::VaultPaths;

    use crate::{Cli, CliError, ListOutputControls, VectorsCommand};

    #[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
    pub(crate) fn handle_vectors_command(
        _cli: &Cli,
        _paths: &VaultPaths,
        _command: &VectorsCommand,
        _interactive_note_selection: bool,
        _list_controls: &ListOutputControls,
        _stdout_is_tty: bool,
        _use_stdout_color: bool,
        _use_stderr_color: bool,
    ) -> Result<(), CliError> {
        Err(CliError::operation(
            "the `vectors` command requires a build with the `vectors` feature enabled",
        ))
    }
}
