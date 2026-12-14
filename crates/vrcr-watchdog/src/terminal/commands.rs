use super::blocks::Item;
use super::renderer::Renderer;
use super::text::normalize_verb;
use crate::adult;
use crate::maintenance::update::CheckStart;
use crate::reports;

pub const MAX_SUGGESTION_SCORE: usize = 3;

pub struct Context<'terminal> {
    pub renderer: &'terminal Renderer,
    pub commands: &'terminal Registry,
}

pub type Handler = fn(&Context<'_>, &str);
#[derive(Clone, Copy)]
pub struct CompletionInput<'text> {
    pub slash: bool,
    pub tokens: &'text [&'text str],
    pub ends_with_space: bool,
}

pub type Completer = fn(&Registry, CompletionInput<'_>) -> Completion;

pub struct Command {
    pub name: String,
    pub description: String,
    handler: Handler,
    completer: Option<Completer>,
}

impl Command {
    pub fn run(&self, context: &Context<'_>, arguments: &str) {
        (self.handler)(context, arguments);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Completion {
    pub replacement: String,
    pub suggestions: Vec<Item>,
}

impl Completion {
    fn replace(text: String) -> Completion {
        Completion {
            replacement: text,
            suggestions: Vec::new(),
        }
    }

    fn list(items: Vec<Item>) -> Completion {
        Completion {
            replacement: String::new(),
            suggestions: items,
        }
    }
}

#[derive(Default)]
pub struct Registry {
    commands: Vec<Command>,
}

fn starts_with_ci(value: &str, prefix: &str) -> bool {
    value.to_lowercase().starts_with(&prefix.to_lowercase())
}

impl Registry {
    pub fn with_defaults() -> Registry {
        let mut registry = Registry::default();
        registry.add("help", "Show commands or get help with one.", help);
        registry.add("status", "Show current video activity.", |context, _| {
            context.renderer.render_status()
        });
        registry.add(
            "repair",
            "Ask Windows again for permission to play videos in public worlds.",
            |context, _| context.renderer.repair(),
        );
        registry.add(
            "update",
            "Check for updates and choose whether to install.",
            update_command,
        );
        registry.add(
            "reports",
            "See or change whether error reports are sent to help fix bugs.",
            reports_command,
        );
        registry.add(
            "adult",
            "See or change whether 18+ content like Fansly is allowed.",
            adult_command,
        );
        registry.add("clear", "Clear the console.", |context, _| {
            context.renderer.clear_screen()
        });
        registry.set_completer("help", complete_help);
        registry.set_completer("update", complete_update);
        registry.set_completer("reports", complete_reports);
        registry.set_completer("adult", complete_adult);
        registry
    }

    pub fn add(&mut self, name: &str, description: &str, handler: Handler) {
        let name = normalize_verb(name);
        assert!(!name.is_empty(), "command name is required");
        self.commands.push(Command {
            name,
            description: description.to_owned(),
            handler,
            completer: None,
        });
    }

    pub fn set_completer(&mut self, name: &str, completer: Completer) {
        let verb = normalize_verb(name);
        let command = self
            .commands
            .iter_mut()
            .rev()
            .find(|command| command.name == verb)
            .unwrap_or_else(|| panic!("unknown command: {name}"));
        command.completer = Some(completer);
    }

    pub fn all(&self) -> &[Command] {
        &self.commands
    }

    pub fn get(&self, verb: &str) -> Option<&Command> {
        let verb = normalize_verb(verb);
        self.commands
            .iter()
            .rev()
            .find(|command| command.name == verb)
    }

    pub fn complete(&self, input: &str) -> Completion {
        let trimmed = input.trim_start();
        let slash = trimmed.starts_with('/');
        let body = if slash { &trimmed[1..] } else { trimmed };
        let ends_with_space = body.chars().last().is_some_and(char::is_whitespace);
        let tokens: Vec<&str> = body
            .split([' ', '\t'])
            .filter(|text| !text.is_empty())
            .collect();
        if !ends_with_space && tokens.len() <= 1 {
            return self.complete_command(slash, tokens.first().copied().unwrap_or(""));
        }
        let Some(first) = tokens.first() else {
            return self.complete_command(slash, "");
        };
        match self.get(first) {
            Some(command) => command
                .completer
                .map_or_else(Completion::default, |callback| {
                    callback(
                        self,
                        CompletionInput {
                            slash,
                            tokens: &tokens,
                            ends_with_space,
                        },
                    )
                }),
            None => Completion::default(),
        }
    }

    pub fn suggest(&self, input: &str) -> String {
        if input.is_empty() || input.chars().last().is_some_and(char::is_whitespace) {
            return String::new();
        }
        let completion = self.complete(input);
        let mut candidate = completion.replacement;
        if candidate.is_empty() && completion.suggestions.len() == 1 {
            candidate.clone_from(&completion.suggestions[0].text);
        }
        if candidate.chars().count() <= input.chars().count() || !starts_with_ci(&candidate, input)
        {
            return String::new();
        }
        candidate.chars().skip(input.chars().count()).collect()
    }

    pub fn nearest(&self, verb: &str, max: usize) -> Vec<Item> {
        let verb = normalize_verb(verb);
        if verb.is_empty() || max == 0 {
            return Vec::new();
        }
        let mut scored: Vec<(&Command, usize)> = self
            .commands
            .iter()
            .filter_map(|command| {
                let best = match_score(&verb, &command.name);
                (best <= MAX_SUGGESTION_SCORE).then_some((command, best))
            })
            .collect();
        scored.sort_by(|first, right| {
            first.1.cmp(&right.1).then_with(|| {
                first
                    .0
                    .name
                    .to_lowercase()
                    .cmp(&right.0.name.to_lowercase())
            })
        });
        scored
            .into_iter()
            .take(max)
            .map(|(command, _)| Item::new(&command.name, &command.description))
            .collect()
    }

    fn complete_command(&self, slash: bool, token: &str) -> Completion {
        let prefix = normalize_verb(token);
        let mut matches: Vec<&Command> = self
            .commands
            .iter()
            .filter(|command| starts_with_ci(&command.name, &prefix))
            .collect();
        matches.sort_by_key(|command| command.name.to_lowercase());
        let lead = if slash { "/" } else { "" };
        if !prefix.is_empty() && matches.len() == 1 {
            return Completion::replace(format!("{lead}{} ", matches[0].name));
        }
        Completion::list(
            matches
                .iter()
                .map(|command| Item::new(format!("{lead}{}", command.name), &command.description))
                .collect(),
        )
    }
}

fn match_score(verb: &str, candidate: &str) -> usize {
    if starts_with_ci(candidate, verb) {
        0
    } else if is_subsequence(verb, candidate) {
        1
    } else {
        edit_distance(verb, candidate)
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let needle: Vec<char> = needle.to_lowercase().chars().collect();
    let mut index = 0;
    for character in haystack.to_lowercase().chars() {
        if index < needle.len() && character == needle[index] {
            index += 1;
        }
    }
    index == needle.len()
}

pub fn edit_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.to_lowercase().chars().collect();
    let right: Vec<char> = right.to_lowercase().chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for row in 1..=left.len() {
        current[0] = row;
        for column in 1..=right.len() {
            let cost = usize::from(left[row - 1] != right[column - 1]);
            current[column] = (current[column - 1] + 1)
                .min(previous[column] + 1)
                .min(previous[column - 1] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn help(context: &Context<'_>, arguments: &str) {
    let wanted = normalize_verb(arguments);
    if wanted.is_empty() {
        context.renderer.render_help(context.commands.all());
        #[cfg(windows)]
        let uninstall_line = "To uninstall, run vrcresolver.Uninstaller.exe from this folder.";
        #[cfg(not(windows))]
        let uninstall_line = "To uninstall, run vrcresolver-uninstaller from this folder.";
        context.renderer.inform(uninstall_line);
    } else if let Some(target) = context.commands.get(&wanted) {
        context.renderer.render_command_help(target);
        match target.name.as_str() {
            "update" => context
                .renderer
                .render_command_options("update", &UPDATE_OPTIONS),
            "reports" => context
                .renderer
                .render_command_options("reports", &REPORTS_OPTIONS),
            "adult" => context
                .renderer
                .render_command_options("adult", &ADULT_OPTIONS),
            _ => {}
        }
    } else {
        context
            .renderer
            .render_unknown_command(&wanted, &context.commands.nearest(&wanted, 3));
    }
}

fn complete_help(registry: &Registry, input: CompletionInput<'_>) -> Completion {
    let CompletionInput {
        slash,
        tokens,
        ends_with_space,
    } = input;
    let prefix = if tokens.len() > 1 && !ends_with_space {
        normalize_verb(tokens[tokens.len() - 1])
    } else {
        String::new()
    };
    let lead = if slash { "/help " } else { "help " };
    let mut matches: Vec<&Command> = registry
        .all()
        .iter()
        .filter(|command| starts_with_ci(&command.name, &prefix))
        .collect();
    matches.sort_by_key(|command| command.name.to_lowercase());
    if matches.len() == 1 {
        return Completion::replace(format!("{lead}{}", matches[0].name));
    }
    Completion::list(
        matches
            .iter()
            .map(|command| Item::new(&command.name, &command.description))
            .collect(),
    )
}

const UPDATE_OPTIONS: [(&str, &str); 2] = [
    ("beta", "Switch to beta releases and check now."),
    ("stable", "Switch to stable releases and check now."),
];

fn update_command(context: &Context<'_>, arguments: &str) {
    let requested = match arguments.trim().to_ascii_lowercase().as_str() {
        "" => None,
        "beta" => Some(true),
        "stable" => Some(false),
        _ => {
            context
                .renderer
                .warn("Type update, update beta or update stable.");
            return;
        }
    };
    let store = context.renderer.settings();
    let switched = requested.is_some_and(|include| include != store.include_prereleases());
    if let Some(include) = requested
        && store.set_include_prereleases(include).is_err()
    {
        context.renderer.error("Couldn't save your update choice.");
        return;
    }
    let channel = if store.include_prereleases() {
        "beta"
    } else {
        "stable"
    };
    let reply = match context.renderer.start_update_check() {
        CheckStart::Started => {
            context
                .renderer
                .inform(&format!("Checking for {channel} updates."));
            return;
        }
        CheckStart::Checking if switched => "Type update again when the current check finishes.",
        CheckStart::Checking => "Already checking for updates.",
        CheckStart::Prompting if switched => "Close the update window, then type update again.",
        CheckStart::Prompting => "The update window is already open.",
        CheckStart::Installing => "An update is already running.",
    };
    if switched {
        context
            .renderer
            .inform(&format!("Switched to {channel} releases. {reply}"));
    } else {
        context.renderer.inform(reply);
    }
}

fn complete_update(_registry: &Registry, input: CompletionInput<'_>) -> Completion {
    complete_option("update", &UPDATE_OPTIONS, input)
}

const REPORTS_OPTIONS: [(&str, &str); 2] = [
    ("on", "Send error reports to help fix bugs."),
    ("off", "Stop sending error reports."),
];

fn reports_command(context: &Context<'_>, arguments: &str) {
    let switch = context.renderer.reports();
    let is_on = match arguments.trim().to_ascii_lowercase().as_str() {
        "" => {
            context.renderer.inform(switch.notice());
            return;
        }
        "on" => true,
        "off" => false,
        _ => {
            context
                .renderer
                .warn("Type reports, reports on, or reports off.");
            return;
        }
    };
    if switch
        .record_choice(context.renderer.settings(), is_on)
        .is_err()
    {
        context
            .renderer
            .error("Couldn't save your error reports choice. It applies until VRCResolver closes.");
        return;
    }
    context.renderer.success(reports::notice(is_on));
}

fn complete_reports(_registry: &Registry, input: CompletionInput<'_>) -> Completion {
    complete_option("reports", &REPORTS_OPTIONS, input)
}

const ADULT_OPTIONS: [(&str, &str); 2] = [
    ("on", "Allow 18+ sites like Fansly."),
    ("off", "Block 18+ sites like Fansly."),
];

fn adult_command(context: &Context<'_>, arguments: &str) {
    let switch = context.renderer.adult();
    let is_on = match arguments.trim().to_ascii_lowercase().as_str() {
        "" => {
            context.renderer.inform(switch.notice());
            return;
        }
        "on" => true,
        "off" => false,
        _ => {
            context.renderer.warn("Type adult, adult on, or adult off.");
            return;
        }
    };
    if switch
        .record_choice(context.renderer.settings(), is_on)
        .is_err()
    {
        context
            .renderer
            .error("Couldn't save your 18+ content choice. It applies until VRCResolver closes.");
        return;
    }
    context.renderer.success(adult::notice(is_on));
}

fn complete_adult(_registry: &Registry, input: CompletionInput<'_>) -> Completion {
    complete_option("adult", &ADULT_OPTIONS, input)
}

fn complete_option(verb: &str, options: &[(&str, &str)], input: CompletionInput<'_>) -> Completion {
    let prefix = match (input.tokens, input.ends_with_space) {
        ([_], true) => "",
        ([_, prefix], false) => prefix,
        _ => return Completion::default(),
    };
    let items: Vec<_> = options
        .iter()
        .filter(|(name, _)| starts_with_ci(name, prefix))
        .map(|(name, description)| Item::new(*name, *description))
        .collect();
    if let [item] = items.as_slice() {
        let slash = if input.slash { "/" } else { "" };
        return Completion::replace(format!("{slash}{verb} {}", item.text));
    }
    Completion::list(items)
}
