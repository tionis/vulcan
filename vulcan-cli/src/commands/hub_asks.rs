//! `vulcan hub ask`, `vulcan hub asks` and `vulcan hub answer`
//! (`docs/specs/hub-attention.md` §9.2).

use vulcan_app::hub::{AnswerInput, AskRequest, AskScope, AskView, HubClient, Priority};

use super::hub::{hub_client, hub_error, parse_priority, read_body};
use crate::cli::{Cli, HubAskAction, HubCommand};
use crate::output::print_json;
use crate::{CliError, OutputFormat};
use vulcan_core::VaultPaths;

pub(crate) fn run(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    match command {
        HubCommand::Answer {
            actor,
            target,
            text,
            retract,
            args,
        } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            answer(cli, &client, args, text.as_deref(), *retract)
        }
        HubCommand::Ask { actor, target, .. } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            let request = ask_request(command)?;
            let outcome = client.ask(&request).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&outcome);
            }
            if outcome.replayed {
                println!("Already asked:");
            }
            print_ask(&outcome.ask);
            crate::commands::hub::print_hints(&outcome.hints);
            Ok(())
        }
        HubCommand::Asks {
            actor,
            target,
            mine,
            action,
        } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            asks(cli, &client, *mine, action.as_ref())
        }
        _ => unreachable!("hub_asks serves ask, asks and answer"),
    }
}

fn ask_request(command: &HubCommand) -> Result<AskRequest, CliError> {
    let HubCommand::Ask {
        to,
        kind,
        title,
        choices,
        action,
        scope_target,
        cost,
        deadline,
        notify,
        thread,
        project,
        thread_type,
        priority,
        idempotency_key,
        file,
        body,
        ..
    } = command
    else {
        unreachable!("ask_request serves `hub ask`")
    };
    let address = |flag: &str, value: &str| {
        value
            .parse()
            .map_err(|message: String| CliError::operation(format!("{flag}: {message}")))
    };
    let body = match (body, file) {
        (Some(body), _) => body.clone(),
        (None, Some(file)) => read_body(file)?,
        (None, None) => String::new(),
    };
    Ok(AskRequest {
        to: Some(address("to", to)?),
        kind: Some(kind.parse().map_err(CliError::operation)?),
        title: title.clone(),
        body,
        choices: choices.clone(),
        scope: action.as_ref().map(|action| AskScope {
            action: action.clone(),
            target: scope_target.clone(),
            cost: cost.clone(),
        }),
        deadline: deadline.clone(),
        notify: notify
            .as_deref()
            .map(|notify| address("--notify", notify))
            .transpose()?,
        thread: thread.clone(),
        priority: priority.as_deref().map_or(Priority::Normal, parse_priority),
        origin: None,
        idempotency_key: idempotency_key.clone(),
        project: project.clone(),
        thread_type: thread_type.clone(),
    })
}

fn answer(
    cli: &Cli,
    client: &HubClient,
    args: &[String],
    text: Option<&str>,
    retract: bool,
) -> Result<(), CliError> {
    if let [thread, post, choice] = args {
        // The form before asks: a tap on a question's choice.
        let outcome = client.answer(thread, post, choice).map_err(hub_error)?;
        if cli.output == OutputFormat::Json {
            return print_json(&outcome);
        }
        println!(
            "{} in “{}” ({})",
            outcome.post.body, outcome.thread.title, outcome.post.id
        );
        return Ok(());
    }
    let id = &args[0];
    if retract {
        if args.len() > 1 {
            return Err(CliError::operation("--retract takes only the ask's id"));
        }
        let view = client.retract_answer(id).map_err(hub_error)?;
        if cli.output == OutputFormat::Json {
            return print_json(&serde_json::json!({ "ask": view }));
        }
        println!("Took the answer back.");
        print_ask(&view);
        return Ok(());
    }
    let input = match (args.get(1), text) {
        (Some(_), Some(_)) => {
            return Err(CliError::operation("give the answer or --text, not both"))
        }
        (None, None) => return Err(CliError::operation("give the answer, or --text")),
        (None, Some(text)) => AnswerInput {
            choice: None,
            text: Some(text.to_string()),
        },
        (Some(answer), None) => {
            // A button label when the ask offers it, otherwise a text.
            let view = client.ask_detail(id).map_err(hub_error)?;
            if view
                .buttons
                .iter()
                .any(|button| button.eq_ignore_ascii_case(answer.trim()))
            {
                AnswerInput {
                    choice: Some(answer.clone()),
                    text: None,
                }
            } else {
                AnswerInput {
                    choice: None,
                    text: Some(answer.clone()),
                }
            }
        }
    };
    let outcome = client.answer_ask(id, &input).map_err(hub_error)?;
    if cli.output == OutputFormat::Json {
        return print_json(&outcome);
    }
    print_ask(&outcome.ask);
    println!("Take it back within 5 seconds: vulcan hub answer {id} --retract");
    Ok(())
}

fn asks(
    cli: &Cli,
    client: &HubClient,
    mine: bool,
    action: Option<&HubAskAction>,
) -> Result<(), CliError> {
    let view = match action {
        None => {
            let list = client.asks(mine).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&list);
            }
            if list.asks.is_empty() {
                println!(
                    "{}",
                    if mine {
                        "You have no asks."
                    } else {
                        "Nothing needs you."
                    }
                );
            }
            for ask in &list.asks {
                print_ask(ask);
            }
            return Ok(());
        }
        Some(HubAskAction::Show { ask }) => client.ask_detail(ask).map_err(hub_error)?,
        Some(HubAskAction::Withdraw { ask, reason }) => client
            .withdraw_ask(ask, reason.as_deref())
            .map_err(hub_error)?,
        Some(HubAskAction::Forward { ask, to }) => {
            let to = to
                .parse()
                .map_err(|message: String| CliError::operation(format!("to: {message}")))?;
            client.forward_ask(ask, &to).map_err(hub_error)?.ask
        }
        Some(HubAskAction::Outcome {
            ask,
            outcome,
            reason,
        }) => client
            .record_outcome(ask, outcome, reason.as_deref())
            .map_err(hub_error)?,
    };
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({ "ask": view }));
    }
    print_ask(&view);
    Ok(())
}

fn print_ask(ask: &AskView) {
    println!(
        "[{}] {} {} → {}: {}",
        ask.state,
        ask.kind.as_str(),
        ask.id,
        ask.to,
        ask.title
    );
    if let Some(scope) = &ask.scope {
        println!("  action: {}", scope.action);
    }
    if !ask.buttons.is_empty() && ask.state == "pending" {
        println!("  answers: {}", ask.buttons.join(" | "));
    }
    if let Some(answer) = &ask.answer {
        let what = answer
            .choice
            .clone()
            .into_iter()
            .chain(answer.text.clone())
            .collect::<Vec<_>>()
            .join(": ");
        println!("  answered by {}: {what}", answer.by.display);
    }
    if let Some(outcome) = &ask.outcome {
        println!("  outcome: {}", outcome.outcome);
    }
    if let Some(reason) = &ask.reason {
        println!("  reason: {reason}");
    }
    println!(
        "  deadline {}, asked by {}",
        ask.deadline, ask.asker.display
    );
}
