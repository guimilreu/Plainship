//! What the assistant and MCP clients can do. Each tool is a request to the
//! panel's own API, so the same checks apply as for a person.

use axum::http::Method;
use serde_json::{Map, Value, json};

use super::redact::{HIDDEN, is_secret_name, looks_secret};
use crate::error::{Error, Result};

/// Longer than any name, address, command or list that makes sense.
const MAX_INPUT: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Only looks.
    Read,
    /// Changes something that is easy to change back.
    Change,
    /// Only runs after a person agrees, in the panel, to exactly this.
    Confirm,
}

/// What to do with what the panel answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Json,
    /// The first event of a stream that never ends.
    First,
    /// A stream that ends, or that is worth reading for a moment.
    Stream,
    /// Variables, of which only the names may leave the server.
    Names,
    /// Not one request. It joins the variables that exist with the new ones.
    MergeVariables,
    /// The same, for the address of a database, which the model never sees.
    Connect,
}

pub struct Tool {
    pub name: &'static str,
    /// For people, like "Restart {name}".
    pub title: &'static str,
    /// For the model.
    pub about: &'static str,
    /// What a person has to know before agreeing.
    pub warning: &'static str,
    pub method: Method,
    pub path: &'static str,
    pub level: Level,
    pub answer: Answer,
    pub fields: &'static [Field],
}

pub struct Field {
    name: &'static str,
    kind: Kind,
    about: &'static str,
    required: bool,
}

enum Kind {
    Text,
    Number,
    Flag,
    /// A JSON Schema, for what is more than one value.
    Other(&'static str),
}

const fn text(name: &'static str, about: &'static str) -> Field {
    field(name, Kind::Text, about, true)
}

const fn number(name: &'static str, about: &'static str) -> Field {
    field(name, Kind::Number, about, true)
}

const fn flag(name: &'static str, about: &'static str) -> Field {
    field(name, Kind::Flag, about, true)
}

const fn field(name: &'static str, kind: Kind, about: &'static str, required: bool) -> Field {
    Field {
        name,
        kind,
        about,
        required,
    }
}

/// The same field, but it can be left out.
const fn or_none(field: Field) -> Field {
    Field {
        required: false,
        ..field
    }
}

const APP: Field = text("name", "The name of the app or database.");
const UNTIL: Field = or_none(number(
    "until",
    "Only what happened until this moment, in Unix seconds.",
));
const FROM: Field = number("from", "Start of the period, in Unix seconds.");
const TO: Field = number("to", "End of the period, in Unix seconds.");
const POINTS: Field = number(
    "points",
    "In how many parts to divide the period, from 1 to 500. 30 is usually enough.",
);
const MEMORY: Field = number("memory_mb", "Memory limit, in MB. 512 is a good start.");
const TASK: Field = number("id", "The task, from list_tasks.");
const PLAN: &str = r#"{"type":"object","properties":{"name":{"type":"string"},"command":{"type":"string"},"cron":{"type":"string"},"minutes":{"type":"integer"},"paused":{"type":"boolean"}},"required":["name","command","cron"],"additionalProperties":false}"#;
const PLANNED: &str = "The command runs in the shell of the container. cron has the 5 usual fields, \
                       in UTC, so convert from the time zone of the person. minutes is how long a \
                       run can take, 60 when left out.";
const REPO: Field = text("repo", "The repository on GitHub, like owner/name.");
const BRANCH: Field = or_none(text("branch", "Left out for the default branch."));
const INSTALLATION: Field = or_none(number(
    "installation_id",
    "The installation of the repository in list_repositories. Needed when it is private.",
));
const ROOT: Field = or_none(text(
    "root_dir",
    "The folder of the app, when it is not the root of the repository.",
));
const DOCKERFILE: Field = or_none(text(
    "dockerfile",
    "The path of a Dockerfile. Left out to find out how to build.",
));
const AUTO_DEPLOY: Field = or_none(flag(
    "auto_deploy",
    "Whether each push deploys. True when left out.",
));

const DEFAULTS: Tool = Tool {
    name: "",
    title: "",
    about: "",
    warning: "",
    method: Method::GET,
    path: "",
    level: Level::Read,
    answer: Answer::Json,
    fields: &[],
};

pub static TOOLS: &[Tool] = &[
    // Looking around.
    Tool {
        name: "list_apps",
        title: "Look at the server and its apps",
        about: "Lists every app and database with its state, what is wrong with it, its domains, \
                current usage and last deploy, and the memory, CPU and disk of the server. Start \
                here.",
        path: "/api/live",
        answer: Answer::First,
        ..DEFAULTS
    },
    Tool {
        name: "show_app",
        title: "Look at {name}",
        about: "Shows one app: settings, source, port, domains, folders and its last deploys with \
                their errors.",
        path: "/api/apps/{name}",
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "read_logs",
        title: "Read the logs of {name}",
        about: "Reads what an app printed, the newest 200 lines at most. Search for a word like \
                error to find a problem in a long log.",
        path: "/api/apps/{name}/logs",
        fields: &[
            APP,
            or_none(text("query", "Only lines with this text.")),
            UNTIL,
            or_none(number("before", "Only lines before the one with this id.")),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "read_deploy_log",
        title: "Read the log of deploy {id} of {name}",
        about: "Reads what happened during a deploy, with the output of the build. The id comes \
                from show_app. A deploy in progress has a log that is not finished.",
        path: "/api/apps/{name}/deploys/{id}/log",
        answer: Answer::Stream,
        fields: &[APP, number("id", "The deploy.")],
        ..DEFAULTS
    },
    Tool {
        name: "app_history",
        title: "Look at the history of {name}",
        about: "Lists what happened to an app: deploys, crashes, stops and changes, with the time.",
        path: "/api/apps/{name}/history",
        fields: &[APP, UNTIL],
        ..DEFAULTS
    },
    Tool {
        name: "app_usage",
        title: "Look at the usage of {name}",
        about: "CPU, memory and traffic of an app over a period.",
        path: "/api/apps/{name}/usage",
        fields: &[APP, FROM, TO, POINTS],
        ..DEFAULTS
    },
    Tool {
        name: "server_usage",
        title: "Look at the usage of the server",
        about: "CPU, memory, disk and traffic of the whole server over a period.",
        path: "/api/usage",
        fields: &[FROM, TO, POINTS],
        ..DEFAULTS
    },
    Tool {
        name: "past_state",
        title: "Look at how everything was",
        about: "The same as list_apps, but at a moment in the past.",
        path: "/api/past",
        fields: &[number("at", "The moment, in Unix seconds.")],
        ..DEFAULTS
    },
    Tool {
        name: "list_troubles",
        title: "Look for problems",
        about: "Lists the crashes and failed deploys of all apps in a period.",
        path: "/api/troubles",
        fields: &[FROM, TO],
        ..DEFAULTS
    },
    Tool {
        name: "show_activity",
        title: "Look at who changed what",
        about: "Lists the last changes made in the panel, and who made them.",
        path: "/api/activity",
        fields: &[or_none(number(
            "before",
            "Only what came before the entry with this id.",
        ))],
        ..DEFAULTS
    },
    Tool {
        name: "show_panel",
        title: "Look at the panel",
        about: "The version and the domain of the panel itself.",
        path: "/api/panel",
        ..DEFAULTS
    },
    // Creating and changing apps.
    Tool {
        name: "create_app_from_repository",
        title: "Create {name} from {repo}",
        about: "Creates an app from a repository on GitHub, and deploys it. The name has small \
                letters, numbers and hyphens.",
        warning: "Its code runs on this server, next to your other apps. Only use code that you trust.",
        method: Method::POST,
        path: "/api/apps",
        level: Level::Confirm,
        fields: &[
            APP,
            MEMORY,
            REPO,
            BRANCH,
            INSTALLATION,
            ROOT,
            DOCKERFILE,
            AUTO_DEPLOY,
        ],
        ..DEFAULTS
    },
    Tool {
        name: "create_app_from_image",
        title: "Create {name} from the image {image}",
        about: "Creates an app from a public Docker image, and deploys it.",
        warning: "Its code runs on this server, next to your other apps. Only use images that you trust.",
        method: Method::POST,
        path: "/api/apps",
        level: Level::Confirm,
        fields: &[
            APP,
            MEMORY,
            text("image", "The image with its tag, like nginx:1.29-alpine."),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "create_database",
        title: "Create the {database} database {name}",
        about: "Creates a database that only the apps of this server can reach.",
        method: Method::POST,
        path: "/api/apps",
        level: Level::Change,
        fields: &[
            APP,
            MEMORY,
            field(
                "database",
                Kind::Other(
                    r#"{"type":"string","enum":["postgres","redis","mysql","mariadb","mongodb"]}"#,
                ),
                "Which one.",
                true,
            ),
            text(
                "version",
                "The major version, like 18 for postgres or 8 for redis.",
            ),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "list_catalog",
        title: "Look at the catalog",
        about: "Lists ready-made apps that can be installed, with the values that each one asks \
                for.",
        path: "/api/catalog",
        ..DEFAULTS
    },
    Tool {
        name: "show_install",
        title: "Look at the installation of {name}",
        about: "Shows how far an app of the catalog is while it installs, or why it failed. After \
                that, show_app has the rest.",
        path: "/api/catalog/installs/{name}",
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "install_from_catalog",
        title: "Install {id} as {name}",
        about: "Installs an app of the catalog, with the databases that it needs. Leave out the \
                values that are passwords or keys: the panel makes them, or the person types them \
                in the form of the catalog.",
        warning: "It runs on this server and uses its memory and disk. With a domain, anyone can open it.",
        method: Method::POST,
        path: "/api/catalog/{id}",
        level: Level::Confirm,
        fields: &[
            text("id", "The id in list_catalog."),
            text("name", "The name for the new app."),
            or_none(text("domain", "The address that people will open.")),
            field(
                "values",
                Kind::Other(r#"{"type":"object","additionalProperties":{"type":"string"}}"#),
                "The values that it asks for, by name. Can be empty.",
                true,
            ),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "restart_app",
        title: "Restart {name}",
        about: "Restarts an app without a new build. It keeps answering during the change.",
        method: Method::POST,
        path: "/api/apps/{name}/restart",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "start_app",
        title: "Start {name}",
        about: "Starts an app that was stopped.",
        method: Method::POST,
        path: "/api/apps/{name}/start",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "stop_app",
        title: "Stop {name}",
        about: "Stops an app until somebody starts it again. Its data stays.",
        warning: "It stops answering until somebody starts it again. Its data stays.",
        method: Method::POST,
        path: "/api/apps/{name}/stop",
        level: Level::Confirm,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "deploy_app",
        title: "Deploy {name}",
        about: "Deploys again from the same source: the newest commit of its branch, or the same \
                image. Follow it with show_app and read_deploy_log.",
        method: Method::POST,
        path: "/api/apps/{name}/deploy",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "deploy_image",
        title: "Deploy the image {image} to {name}",
        about: "Changes the image that an app runs, for example to another version.",
        warning: "The app starts to run this image, with access to its variables and data.",
        method: Method::POST,
        path: "/api/apps/{name}/deploy",
        level: Level::Confirm,
        fields: &[APP, text("image", "The image with its tag.")],
        ..DEFAULTS
    },
    Tool {
        name: "cancel_deploy",
        title: "Cancel the deploy of {name}",
        about: "Stops a deploy that is in progress. The version before keeps running.",
        method: Method::POST,
        path: "/api/apps/{name}/cancel",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "retry_deploy",
        title: "Try the last deploy of {name} again",
        about: "Tries a failed deploy again, with the same version.",
        method: Method::POST,
        path: "/api/apps/{name}/retry",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "roll_back",
        title: "Go back to deploy {deploy_id} of {name}",
        about: "Runs the version of an earlier deploy that succeeded, from show_app.",
        method: Method::POST,
        path: "/api/apps/{name}/rollback",
        level: Level::Change,
        fields: &[APP, number("deploy_id", "The earlier deploy.")],
        ..DEFAULTS
    },
    Tool {
        name: "set_limits",
        title: "Change the settings of {name}",
        about: "Changes memory, CPU, port and health check, and restarts the app. It replaces all \
                four, so send the values from show_app for what stays.",
        method: Method::PUT,
        path: "/api/apps/{name}/settings",
        level: Level::Change,
        fields: &[
            APP,
            MEMORY,
            or_none(number(
                "cpu_millis",
                "CPU limit in thousandths of a core. Left out for no limit.",
            )),
            or_none(number(
                "port",
                "Where the app listens. Left out to find it out.",
            )),
            or_none(text(
                "health_path",
                "A path that answers when the app is ready, like /health.",
            )),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "set_source",
        title: "Change the source of {name} to {repo}",
        about: "Changes the repository, branch, folder or Dockerfile of an app. The next deploy \
                uses it. It replaces everything, so send the values from show_app for what stays.",
        warning: "The next deploy builds and runs the code from there, with access to the \
                  variables and data of the app.",
        method: Method::PUT,
        path: "/api/apps/{name}/source",
        level: Level::Confirm,
        fields: &[
            APP,
            REPO,
            BRANCH,
            INSTALLATION,
            ROOT,
            DOCKERFILE,
            AUTO_DEPLOY,
        ],
        ..DEFAULTS
    },
    Tool {
        name: "delete_app",
        title: "Delete {name}",
        about: "Deletes an app or database with its data, logs and history. Backups that are \
                somewhere else stay.",
        warning: "Its data, variables, logs and history are deleted too. This cannot be undone.",
        method: Method::DELETE,
        path: "/api/apps/{name}",
        level: Level::Confirm,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "list_variables",
        title: "Look at the names of the variables of {name}",
        about: "Lists the names of the environment variables of an app. Their values never leave \
                the server.",
        path: "/api/apps/{name}/env",
        answer: Answer::Names,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "set_variables",
        title: "Change the variables of {name}",
        about: "Adds, replaces or removes environment variables, and restarts the app. The others \
                stay as they are. Only for values that are not secret. Passwords, keys and tokens \
                are typed by the person in the Settings tab of the app.",
        warning: "The app restarts with these variables. Old values are lost.",
        method: Method::PUT,
        path: "/api/apps/{name}/env",
        level: Level::Confirm,
        answer: Answer::MergeVariables,
        fields: &[
            APP,
            field(
                "set",
                Kind::Other(r#"{"type":"object","additionalProperties":{"type":"string"}}"#),
                "New values by name, like {\"NODE_ENV\": \"production\"}.",
                false,
            ),
            field(
                "remove",
                Kind::Other(r#"{"type":"array","items":{"type":"string"}}"#),
                "The names to remove.",
                false,
            ),
        ],
    },
    Tool {
        name: "connect_database",
        title: "Connect {name} to the database {database}",
        about: "Puts the private address of a database of this server, with its password, in a \
                variable of an app, and restarts the app. The panel fills in the value, and nobody \
                has to see it.",
        warning: "The app restarts. If the variable exists, its old value is lost.",
        method: Method::PUT,
        path: "/api/apps/{name}/env",
        level: Level::Confirm,
        answer: Answer::Connect,
        fields: &[
            APP,
            text("database", "The name of the database in list_apps."),
            text(
                "variable",
                "The variable that the app reads, usually DATABASE_URL or REDIS_URL.",
            ),
        ],
    },
    // Domains.
    Tool {
        name: "add_domain",
        title: "Add {domain} to {name}",
        about: "Makes an app answer at a domain, with HTTPS. The person has to point the domain \
                to this server where they bought it.",
        warning: "Anyone who knows the domain can open the app.",
        method: Method::POST,
        path: "/api/apps/{name}/domains",
        level: Level::Confirm,
        fields: &[
            APP,
            text("domain", "Like shop.example.com."),
            or_none(text(
                "redirect_to",
                "Another domain of the same app that this one leads to, like for www.",
            )),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "redirect_domain",
        title: "Change where {domain} leads",
        about: "Makes a domain of an app redirect to another domain of the same app, or stop \
                redirecting.",
        method: Method::PUT,
        path: "/api/apps/{name}/domains/{domain}",
        level: Level::Change,
        fields: &[
            APP,
            text("domain", "The domain that redirects."),
            field(
                "redirect_to",
                Kind::Other(r#"{"type":["string","null"]}"#),
                "The other domain, or null to stop redirecting.",
                true,
            ),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "remove_domain",
        title: "Remove {domain} from {name}",
        about: "Makes an app stop answering at a domain.",
        warning: "Nobody can open the app at this address anymore.",
        method: Method::DELETE,
        path: "/api/apps/{name}/domains/{domain}",
        level: Level::Confirm,
        fields: &[APP, text("domain", "The domain.")],
        ..DEFAULTS
    },
    Tool {
        name: "set_panel_domain",
        title: "Change the address of the panel",
        about: "Changes the domain where the panel itself answers.",
        warning: "The panel answers at the new address, and not at the old one. If the domain does \
                  not point to this server, you may lose access through it.",
        method: Method::PUT,
        path: "/api/panel/domain",
        level: Level::Confirm,
        fields: &[field(
            "domain",
            Kind::Other(r#"{"type":["string","null"]}"#),
            "The domain, or null for none.",
            true,
        )],
        ..DEFAULTS
    },
    // Inside an app.
    Tool {
        name: "run_command",
        title: "Run a command inside {name}",
        about: "Runs a command inside a running app, like a migration, and answers its output and \
                exit code. For what no other tool can do.",
        warning: "It can read and change everything that the app can.",
        method: Method::POST,
        path: "/api/apps/{name}/commands",
        level: Level::Confirm,
        fields: &[APP, text("command", "For the shell of the container.")],
        ..DEFAULTS
    },
    Tool {
        name: "list_files",
        title: "Look at the files of {name}",
        about: "Lists a folder that an app keeps, or all of those folders when there is no path.",
        path: "/api/apps/{name}/files",
        fields: &[
            APP,
            or_none(text(
                "path",
                "A full path inside a folder that the app keeps, like /data/my files. Write \
                 spaces and accents as they are, and not as %20.",
            )),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "read_file",
        title: "Read the file {path} of {name}",
        about: "Reads a text file in a folder that an app keeps. The beginning, if it is long.",
        warning: "What is in the file goes to the model. Passwords that Plainship knows are \
                  hidden, but it cannot know every secret that a file may have.",
        path: "/api/apps/{name}/files/text",
        level: Level::Confirm,
        fields: &[
            APP,
            text("path", "A full path, written like in list_files."),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "list_tasks",
        title: "Look at the scheduled tasks of {name}",
        about: "Lists the commands that run on a schedule inside an app.",
        path: "/api/apps/{name}/tasks",
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "task_runs",
        title: "Look at the last runs of a task of {name}",
        about: "Lists when a scheduled task ran, and how it ended.",
        path: "/api/apps/{name}/tasks/{id}/runs",
        fields: &[APP, TASK],
        ..DEFAULTS
    },
    Tool {
        name: "create_task",
        title: "Schedule a command in {name}",
        about: "Creates a command that runs on a schedule inside an app.",
        warning: "The command runs again and again, without asking.",
        method: Method::POST,
        path: "/api/apps/{name}/tasks",
        level: Level::Confirm,
        fields: &[APP, field("task", Kind::Other(PLAN), PLANNED, true)],
        ..DEFAULTS
    },
    Tool {
        name: "change_task",
        title: "Change a scheduled task of {name}",
        about: "Changes a scheduled command. It replaces everything.",
        warning: "The command runs again and again, without asking.",
        method: Method::PUT,
        path: "/api/apps/{name}/tasks/{id}",
        level: Level::Confirm,
        fields: &[APP, TASK, field("task", Kind::Other(PLAN), PLANNED, true)],
        ..DEFAULTS
    },
    Tool {
        name: "run_task",
        title: "Run a scheduled task of {name} now",
        about: "Runs a scheduled command now, without changing its schedule.",
        warning: "The command runs right away.",
        method: Method::POST,
        path: "/api/apps/{name}/tasks/{id}/run",
        level: Level::Confirm,
        fields: &[APP, TASK],
        ..DEFAULTS
    },
    Tool {
        name: "cancel_task",
        title: "Stop the current run of a task of {name}",
        about: "Stops a scheduled command that is running now. Its schedule stays.",
        method: Method::POST,
        path: "/api/apps/{name}/tasks/{id}/cancel",
        level: Level::Change,
        fields: &[APP, TASK],
        ..DEFAULTS
    },
    Tool {
        name: "delete_task",
        title: "Delete a scheduled task of {name}",
        about: "Deletes a scheduled command.",
        warning: "It does not run anymore, and its past runs are deleted.",
        method: Method::DELETE,
        path: "/api/apps/{name}/tasks/{id}",
        level: Level::Confirm,
        fields: &[APP, TASK],
        ..DEFAULTS
    },
    Tool {
        name: "set_folders",
        title: "Change the folders that {name} keeps",
        about: "Sets the folders of an app that outlive its deploys. It replaces the list, so send \
                the ones from show_app too.",
        warning: "A folder that is not in the list anymore is deleted after a few days.",
        method: Method::PUT,
        path: "/api/apps/{name}/folders",
        level: Level::Confirm,
        fields: &[
            APP,
            field(
                "folders",
                Kind::Other(r#"{"type":"array","items":{"type":"string"}}"#),
                "Full paths, like /app/uploads.",
                true,
            ),
        ],
        ..DEFAULTS
    },
    // Backups.
    Tool {
        name: "list_backups",
        title: "Look at the backups of {name}",
        about: "Lists the backups of an app or database, their schedule, and the data that a \
                restore replaced.",
        path: "/api/apps/{name}/backups",
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "list_other_backups",
        title: "Look for other backups for {name}",
        about: "Lists backups of other apps, also deleted ones, that can be restored into this \
                one.",
        path: "/api/apps/{name}/backups/others",
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "back_up",
        title: "Back up {name}",
        about: "Makes a backup now.",
        method: Method::POST,
        path: "/api/apps/{name}/backups",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "cancel_backup",
        title: "Cancel the backup of {name}",
        about: "Stops a backup that is in progress.",
        method: Method::POST,
        path: "/api/apps/{name}/backups/cancel",
        level: Level::Change,
        fields: &[APP],
        ..DEFAULTS
    },
    Tool {
        name: "schedule_backups",
        title: "Change when {name} is backed up",
        about: "Changes how often an app is backed up, and how many backups stay.",
        warning: "Backups over the new number are deleted.",
        method: Method::PUT,
        path: "/api/apps/{name}/backups",
        level: Level::Confirm,
        fields: &[
            APP,
            number("every_hours", "0 for never."),
            number("at_minute", "Minutes after midnight, in UTC."),
            number("keep", "How many stay."),
            flag(
                "pause",
                "Whether the app waits while its folders are copied.",
            ),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "restore_backup",
        title: "Restore a backup of {name}",
        about: "Replaces the data of an app with a backup from list_backups or list_other_backups. \
                What it replaces stays for a few days, for undo_restore.",
        warning: "The data that it has now is replaced. You can undo this for a few days.",
        method: Method::POST,
        path: "/api/apps/{name}/restore",
        level: Level::Confirm,
        fields: &[APP, text("key", "The key of the backup.")],
        ..DEFAULTS
    },
    Tool {
        name: "undo_restore",
        title: "Undo a restore of {name}",
        about: "Puts back the data that a restore replaced.",
        warning: "The data that it has now is replaced with the data from before the restore.",
        method: Method::POST,
        path: "/api/apps/{name}/restore/undo",
        level: Level::Confirm,
        fields: &[
            APP,
            number("at", "Which one, from `replaced` in list_backups."),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "show_backup_place",
        title: "Look at where backups go",
        about: "Shows the storage where backups go. The person sets it up in Settings, because it \
                needs a key.",
        path: "/api/backups",
        ..DEFAULTS
    },
    Tool {
        name: "forget_backup_place",
        title: "Disconnect the place where backups go",
        about: "Makes the panel forget the storage of the backups. The files there stay.",
        warning: "No app is backed up anymore. The files that are already there stay.",
        method: Method::DELETE,
        path: "/api/backups",
        level: Level::Confirm,
        ..DEFAULTS
    },
    // The server.
    Tool {
        name: "show_disk",
        title: "Look at the disk",
        about: "Shows what uses the disk, and how much can be cleaned.",
        path: "/api/disk",
        ..DEFAULTS
    },
    Tool {
        name: "clean_disk",
        title: "Clean the disk",
        about: "Deletes images and build files that no app needs.",
        warning: "Old images and build files are deleted. The next builds can take longer.",
        method: Method::POST,
        path: "/api/disk/clean",
        level: Level::Confirm,
        ..DEFAULTS
    },
    Tool {
        name: "show_upgrade",
        title: "Look for a new version of Plainship",
        about: "Shows whether there is a newer version of Plainship.",
        path: "/api/upgrade",
        ..DEFAULTS
    },
    Tool {
        name: "upgrade",
        title: "Upgrade Plainship to {version}",
        about: "Installs a newer version of Plainship, one of those in show_upgrade.",
        warning: "The panel restarts. Your apps keep running.",
        method: Method::POST,
        path: "/api/upgrade",
        level: Level::Confirm,
        fields: &[text("version", "Like 1.2.0.")],
        ..DEFAULTS
    },
    Tool {
        name: "show_panel_backup",
        title: "Look at the backup of the panel",
        about: "Shows how the panel itself is backed up.",
        path: "/api/panel/backup",
        ..DEFAULTS
    },
    Tool {
        name: "back_up_panel",
        title: "Back up the panel",
        about: "Makes a backup of the panel itself now.",
        method: Method::POST,
        path: "/api/panel/backup/run",
        level: Level::Change,
        ..DEFAULTS
    },
    Tool {
        name: "show_alerts",
        title: "Look at the alerts",
        about: "Shows who is told when something goes wrong, and when. The person changes it in \
                Settings, because it needs a password or a private address.",
        path: "/api/alerts",
        ..DEFAULTS
    },
    Tool {
        name: "test_alerts",
        title: "Send a test alert",
        about: "Sends an alert to check that it arrives.",
        method: Method::POST,
        path: "/api/alerts/test",
        level: Level::Change,
        ..DEFAULTS
    },
    Tool {
        name: "show_log_storage",
        title: "Look at how long logs stay",
        about: "Shows for how many days logs stay, and the space that they use.",
        path: "/api/retention",
        ..DEFAULTS
    },
    Tool {
        name: "set_log_storage",
        title: "Change how long logs stay",
        about: "Changes for how many days logs stay, and their maximum size.",
        warning: "Logs over the new limits are deleted.",
        method: Method::PUT,
        path: "/api/retention",
        level: Level::Confirm,
        fields: &[
            number("days", "From 1 to 365."),
            number("megabytes", "The maximum size of all logs."),
        ],
        ..DEFAULTS
    },
    Tool {
        name: "show_github",
        title: "Look at the connection with GitHub",
        about: "Shows whether GitHub is connected. The person connects it in Settings.",
        path: "/api/github",
        ..DEFAULTS
    },
    Tool {
        name: "list_repositories",
        title: "Look at the repositories",
        about: "Lists the repositories that GitHub lets the panel use.",
        path: "/api/github/repositories",
        ..DEFAULTS
    },
    Tool {
        name: "disconnect_github",
        title: "Disconnect GitHub",
        about: "Makes the panel forget its connection with GitHub.",
        warning: "Private repositories cannot be deployed, and pushes do not deploy anymore.",
        method: Method::DELETE,
        path: "/api/github",
        level: Level::Confirm,
        ..DEFAULTS
    },
];

/// Fields whose value is the whole body, because the route takes a list or an
/// object without a name around it.
const WHOLE_BODY: [&str; 2] = ["folders", "task"];

/// A request to the panel, exactly as it will run.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub path: String,
    pub body: Option<Value>,
}

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

impl Tool {
    pub fn schema(&self) -> Value {
        let properties: Map<_, _> = self
            .fields
            .iter()
            .map(|field| {
                let mut schema = match field.kind {
                    Kind::Text => json!({ "type": "string" }),
                    Kind::Number => json!({ "type": "integer" }),
                    Kind::Flag => json!({ "type": "boolean" }),
                    Kind::Other(schema) => serde_json::from_str(schema).unwrap_or_default(),
                };
                schema["description"] = field.about.into();
                (field.name.to_owned(), schema)
            })
            .collect();
        let required = self.fields.iter().filter(|field| field.required);
        let required: Vec<_> = required.map(|field| field.name).collect();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    /// Turns what a model sent into a request. Models make mistakes, so what
    /// does not fit is refused with a message that helps them.
    pub fn call(&self, input: &Value) -> Result<Call> {
        let Value::Object(input) = input else {
            return Err(Error::Invalid("The input must be a JSON object.".into()));
        };
        if input.values().map(size).sum::<usize>() > MAX_INPUT {
            return Err(Error::Invalid("The input is too long.".into()));
        }
        if Value::Object(input.clone()).to_string().contains(HIDDEN) {
            return Err(Error::Invalid(format!(
                "{HIDDEN} stands for a secret that only the person can type, in the panel."
            )));
        }
        for name in input.keys() {
            if !self.fields.iter().any(|field| field.name == name) {
                return Err(Error::Invalid(format!(
                    "{} has no field called {name}.",
                    self.name
                )));
            }
        }
        let mut path = self.path.to_owned();
        let mut rest = Map::new();
        let mut whole = None;
        for field in self.fields {
            let value = match input.get(field.name) {
                None if field.required => {
                    return Err(Error::Invalid(format!("{} is missing.", field.name)));
                }
                // Models like to send null for what they leave out.
                Some(Value::Null) if !field.required => continue,
                None => continue,
                Some(value) => value,
            };
            field.check(value)?;
            refuse_secrets(value)?;
            let place = format!("{{{}}}", field.name);
            if self.path.contains(&place) {
                let value = plain(value);
                if value.is_empty() {
                    return Err(Error::Invalid(format!("{} is empty.", field.name)));
                }
                path = path.replace(&place, &encode(&value));
            } else if WHOLE_BODY.contains(&field.name) {
                whole = Some(value.clone());
            } else {
                rest.insert(field.name.to_owned(), value.clone());
            }
        }
        if self.method == Method::GET {
            for (index, (name, value)) in rest.iter().enumerate() {
                let start = if index == 0 { '?' } else { '&' };
                path += &format!("{start}{name}={}", encode(&plain(value)));
            }
            return Ok(Call { path, body: None });
        }
        let body = whole.or_else(|| (!rest.is_empty()).then_some(Value::Object(rest)));
        Ok(Call { path, body })
    }

    /// The title with the values that it mentions.
    pub fn describe(&self, input: &Value) -> String {
        let mut title = self.title.to_owned();
        for field in self.fields {
            let value = input.get(field.name).map(plain).unwrap_or_default();
            title = title.replace(&format!("{{{}}}", field.name), &shorten(&value, 80));
        }
        visible(&title)
    }

    /// Everything else that was asked for, so that a person agrees to all of it
    /// and not only to the title.
    pub fn details(&self, input: &Value) -> Vec<(String, String)> {
        let Value::Object(input) = input else {
            return Vec::new();
        };
        // These requests replace everything, also what they do not mention.
        let replaces = self.method == Method::PUT && self.answer == Answer::Json;
        let left_out = self
            .fields
            .iter()
            .filter(|field| replaces && input.get(field.name).is_none_or(Value::is_null))
            .map(|field| (field.name.replace('_', " "), "back to the default".into()));
        input
            .iter()
            .filter(|(_, value)| !(replaces && value.is_null()))
            .filter(|(name, value)| {
                let in_title = self.title.contains(&format!("{{{name}}}"));
                // A long value is cut in the title.
                !in_title || plain(value).chars().count() > 80
            })
            .flat_map(|(name, value)| match value {
                Value::Object(values) => values
                    .iter()
                    .map(|(key, value)| (key.clone(), plain(value)))
                    .collect(),
                Value::Array(values) => {
                    let values: Vec<_> = values.iter().map(plain).collect();
                    vec![(name.replace('_', " "), values.join("\n"))]
                }
                value => vec![(name.replace('_', " "), plain(value))],
            })
            .chain(left_out)
            .map(|(name, value)| (visible(&name), visible(&value)))
            .collect()
    }
}

/// Values by name are variables, or answers for the catalog. A model must not
/// write the ones that are secret, because it would have to know them.
fn refuse_secrets(value: &Value) -> Result<()> {
    let Value::Object(values) = value else {
        return Ok(());
    };
    for (name, value) in values {
        let value = value.as_str().unwrap_or_default();
        if !value.is_empty() && (is_secret_name(name) || looks_secret(value)) {
            return Err(Error::Invalid(format!(
                "{name} looks like a secret. The person has to type it in the Settings tab of the \
                 app, so that it never leaves the server."
            )));
        }
    }
    Ok(())
}

impl Field {
    fn check(&self, value: &Value) -> Result<()> {
        let (fits, expected) = match self.kind {
            Kind::Text => (value.is_string(), "text"),
            Kind::Number => (value.is_i64(), "a whole number"),
            Kind::Flag => (value.is_boolean(), "true or false"),
            Kind::Other(schema) => {
                let schema: Value = serde_json::from_str(schema).unwrap_or_default();
                return if fits(&schema, value) {
                    Ok(())
                } else {
                    Err(Error::Invalid(format!(
                        "{} does not match its schema: {schema}",
                        self.name
                    )))
                };
            }
        };
        if fits {
            Ok(())
        } else {
            Err(Error::Invalid(format!("{} must be {expected}.", self.name)))
        }
    }
}

/// Covers the small part of JSON Schema that the table uses.
fn fits(schema: &Value, value: &Value) -> bool {
    let named = |name: &str| match name {
        "string" => value.is_string(),
        "null" => value.is_null(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => false,
    };
    let kind = match &schema["type"] {
        Value::String(name) => named(name),
        Value::Array(names) => names.iter().filter_map(Value::as_str).any(named),
        _ => false,
    };
    let choices = schema["enum"].as_array();
    let inside = match value {
        Value::Object(values) if schema["additionalProperties"].is_object() => values
            .values()
            .all(|value| fits(&schema["additionalProperties"], value)),
        // What a person would be shown, but does nothing.
        Value::Object(values) if schema["additionalProperties"] == false => values
            .keys()
            .all(|name| schema["properties"].get(name).is_some()),
        Value::Array(values) => values.iter().all(|value| fits(&schema["items"], value)),
        _ => true,
    };
    kind && inside && choices.is_none_or(|choices| choices.contains(value))
}

fn size(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        other => other.to_string().len(),
    }
}

/// How a person would write it.
pub fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "none".into(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        other => other.to_string(),
    }
}

/// Characters that hide or reorder the text around them would let a person
/// agree to something else than what they see.
fn visible(text: &str) -> String {
    let mut shown = String::new();
    for c in text.chars() {
        let hides = c.is_control() && c != '\n' && c != '\t'
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}');
        if hides {
            shown += &format!("\\u{{{:x}}}", u32::from(c));
        } else {
            shown.push(c);
        }
    }
    shown
}

pub fn shorten(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// So that a value stays one part of the address, whatever is in it.
fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(byte.into());
        } else {
            encoded += &format!("%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Routes that change something and that no tool may reach, with the reason.
    const NEVER: [(&str, &str); 17] = [
        ("POST /api/sign-out", "sessions belong to people"),
        ("PUT /api/password", "decides who gets in"),
        ("POST /api/two-factor", "decides who gets in"),
        ("POST /api/two-factor/confirm", "decides who gets in"),
        ("POST /api/two-factor/codes", "decides who gets in"),
        ("POST /api/two-factor/off", "decides who gets in"),
        ("PUT /api/alerts", "takes a password"),
        ("PUT /api/backups", "takes a secret key"),
        ("PUT /api/panel/backup", "answers with the recovery code"),
        (
            "DELETE /api/apps/{name}/steps",
            "a person says when they are done",
        ),
        (
            "PUT /api/upgrade",
            "the person decides what leaves the server",
        ),
        ("/api/recovery", "belongs to whoever brings back a server"),
        ("POST /api/github/manifest", "only works in a browser"),
        ("POST /api/github/connect", "only works in a browser"),
        ("/api/assistant", "its own settings, keys and confirmations"),
        (
            "/api/apps/{name}/terminals",
            "a terminal skips every question",
        ),
        ("/api/sessions", "sessions belong to people"),
    ];

    /// Reads the private routes from the source, because a router cannot list
    /// them.
    fn routes() -> HashSet<String> {
        let source = include_str!("../http/mod.rs");
        let start = source.find("let private").unwrap();
        let end = source.find("let public").unwrap();
        let mut routes = HashSet::new();
        for route in source[start..end].split(".route(").skip(1) {
            let mut quoted = route.split('"');
            let path = quoted.nth(1).unwrap();
            let handlers = &route[route.find(path).unwrap() + path.len()..];
            for method in ["get", "post", "put", "delete", "patch"] {
                let call = format!("{method}(");
                let found = handlers.match_indices(&call).any(|(at, _)| {
                    let before = handlers[..at].chars().next_back();
                    !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                });
                if found {
                    routes.insert(format!("{} {path}", method.to_uppercase()));
                }
            }
        }
        routes
    }

    fn route(tool: &Tool) -> String {
        format!("{} {}", tool.method, tool.path)
    }

    #[test]
    fn every_change_is_a_tool_or_is_refused_on_purpose() {
        let routes = routes();
        assert!(routes.len() > 40, "{routes:?}");
        let tools: HashSet<_> = TOOLS.iter().map(route).collect();
        for route in &routes {
            let (method, path) = route.split_once(' ').unwrap();
            let never = NEVER
                .iter()
                .any(|(never, _)| route == never || path.starts_with(never));
            assert!(!(never && tools.contains(route)), "{route} is forbidden");
            assert!(
                method == "GET" || never || tools.contains(route),
                "{route} is neither a tool nor in NEVER"
            );
        }
        for tool in &tools {
            assert!(routes.contains(tool), "{tool} does not exist");
        }
    }

    #[test]
    fn what_cannot_be_taken_back_asks_first() {
        let mut names = HashSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name), "{} is there twice", tool.name);
            if tool.method == Method::DELETE {
                assert_eq!(tool.level, Level::Confirm, "{}", tool.name);
            }
            if tool.level == Level::Read {
                assert_eq!(tool.method, Method::GET, "{}", tool.name);
            }
            assert_eq!(
                tool.level == Level::Confirm,
                !tool.warning.is_empty(),
                "{}",
                tool.name
            );
            for part in tool.path.split('/').filter(|part| part.starts_with('{')) {
                let name = part.trim_matches(['{', '}']);
                let field = tool.fields.iter().find(|field| field.name == name);
                assert!(field.is_some_and(|field| field.required), "{}", tool.name);
            }
        }
        for name in [
            "delete_app",
            "restore_backup",
            "undo_restore",
            "run_command",
            "read_file",
            "create_task",
            "change_task",
            "run_task",
            "delete_task",
            "schedule_backups",
            "set_panel_domain",
            "set_variables",
            "set_folders",
            "upgrade",
            "clean_disk",
            "create_app_from_repository",
            "create_app_from_image",
            "install_from_catalog",
            "add_domain",
        ] {
            assert_eq!(find(name).unwrap().level, Level::Confirm, "{name}");
        }
    }

    #[test]
    fn input_becomes_one_request_and_nothing_else() {
        let call = |name: &str, input| find(name).unwrap().call(&input);
        assert_eq!(
            call("restart_app", json!({ "name": "../password?x=/" })).unwrap(),
            Call {
                path: "/api/apps/..%2Fpassword%3Fx%3D%2F/restart".into(),
                body: None
            }
        );
        assert_eq!(
            call(
                "read_logs",
                json!({ "name": "shop", "query": "a&b", "until": null })
            )
            .unwrap(),
            Call {
                path: "/api/apps/shop/logs?query=a%26b".into(),
                body: None
            }
        );
        assert_eq!(
            call("set_folders", json!({ "name": "shop", "folders": ["/a"] })).unwrap(),
            Call {
                path: "/api/apps/shop/folders".into(),
                body: Some(json!(["/a"]))
            }
        );
        for (name, input) in [
            ("restart_app", json!({})),
            ("restart_app", json!({ "name": "" })),
            ("restart_app", json!({ "name": 1 })),
            ("restart_app", json!({ "name": "shop", "image": "x" })),
            ("restart_app", json!("shop")),
            ("roll_back", json!({ "name": "shop", "deploy_id": "1" })),
            (
                "set_variables",
                json!({ "name": "shop", "set": { "A": 1 } }),
            ),
            (
                "set_variables",
                json!({ "name": "shop", "set": { "API_TOKEN": "x" } }),
            ),
            (
                "run_command",
                json!({ "name": "shop", "command": "login [hidden]" }),
            ),
            ("set_folders", json!({ "name": "shop", "folders": [1] })),
            (
                "create_task",
                json!({ "name": "shop", "task": {
                    "name": "a", "command": "b", "cron": "0 0 * * *", "safe": true
                } }),
            ),
            (
                "create_database",
                json!({ "name": "db", "memory_mb": 1, "database": "x", "version": "1" }),
            ),
            (
                "run_command",
                json!({ "name": "a", "command": "x".repeat(MAX_INPUT + 1) }),
            ),
        ] {
            assert!(call(name, input.clone()).is_err(), "{name} {input}");
        }
    }

    #[test]
    fn a_person_sees_everything_that_will_run() {
        let input = json!({ "name": "shop", "command": "rm -rf /data" });
        let tool = find("run_command").unwrap();
        assert_eq!(tool.describe(&input), "Run a command inside shop");
        assert_eq!(
            tool.details(&input),
            [("command".to_owned(), "rm -rf /data".to_owned())]
        );
        let input = json!({ "name": "shop", "set": { "MODE": "live" }, "remove": ["OLD"] });
        let details = find("set_variables").unwrap().details(&input);
        assert!(details.contains(&("MODE".into(), "live".into())));
        assert!(details.contains(&("remove".into(), "OLD".into())));
        let input = json!({ "name": "shop", "command": "echo \u{202e}hi" });
        let details = find("run_command").unwrap().details(&input);
        assert_eq!(details[0].1, "echo \\u{202e}hi");
        let input = json!({ "name": "shop", "repo": "acme/shop", "branch": null });
        let details = find("set_source").unwrap().details(&input);
        assert!(details.contains(&("branch".into(), "back to the default".into())));
        assert!(details.contains(&("root dir".into(), "back to the default".into())));
    }
}
