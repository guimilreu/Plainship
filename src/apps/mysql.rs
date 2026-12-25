//! What is particular to MySQL and MariaDB, which are almost the same.

use axum::body::Bytes;
use futures_util::{Stream, StreamExt, stream};

use super::{
    Apps,
    data::{Kind, Loaded, Target, command, count},
};
use crate::{
    error::{Error, Result},
    storage::decompress,
};

/// Gives the password to a program without showing it in the list of
/// processes. The container already has it.
const WITH_PASSWORD: &str = r#"MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec "$@""#;
const NOT_SYSTEM: &str = "NOT IN ('mysql', 'sys', 'information_schema', 'performance_schema')";
/// Long enough for any row, also when it is written as text.
const LARGEST_PACKET: &str = "--max-allowed-packet=1G";
/// How many accounts one question is about.
const ACCOUNTS: usize = 100;

type Script = Box<dyn Stream<Item = Result<Bytes>> + Send + Unpin>;

pub(super) fn arguments(memory_mb: i64, kind: Kind) -> Vec<String> {
    // The rest is for connections, and for the server itself. MySQL only uses
    // whole pieces of this size.
    const PIECE: i64 = 128;
    let cache = ((memory_mb - 256) / 2 / PIECE * PIECE).max(PIECE / 2);
    let mut arguments = vec![format!("--innodb-buffer-pool-size={cache}M")];
    if kind == Kind::Mysql {
        // It keeps a month of changes for copies of the server, and there are
        // none. A second protocol and statistics take memory that a small
        // server does not have.
        arguments.push("--skip-log-bin".into());
        arguments.push("--mysqlx=OFF".into());
        if memory_mb < 1024 {
            arguments.push("--performance-schema=OFF".into());
        }
    }
    arguments
}

fn with_password<'a>(program: &'a str, arguments: &[&'a str]) -> Vec<&'a str> {
    let start = ["sh", "-c", WITH_PASSWORD, "sh", program, "--user=root"];
    [&start, arguments].concat()
}

fn client(kind: Kind) -> &'static str {
    match kind {
        Kind::Mariadb => "mariadb",
        _ => "mysql",
    }
}

fn lines(statements: &[String]) -> Bytes {
    let text: String = statements.iter().map(|s| format!("{s};\n")).collect();
    Bytes::from(text)
}

impl Apps {
    pub(super) async fn mysql_answers(&self, kind: Kind, id: &str) -> Result<bool> {
        // While it prepares the data for the first time, it does not listen on
        // any address.
        let command = with_password(client(kind), &["--host=127.0.0.1", "--execute=SELECT 1"]);
        Ok(self.engine.exec(id, &command).await?.0 == 0)
    }

    async fn mysql_query(&self, kind: Kind, id: &str, query: &str) -> Result<Vec<String>> {
        let query = format!("--execute={query}");
        let arguments = ["--batch", "--raw", "--skip-column-names", &query];
        let command = with_password(client(kind), &arguments);
        match self.engine.exec(id, &command).await? {
            (0, text) => Ok(text.lines().map(str::to_owned).collect()),
            (_, text) => Err(Error::Internal(text.trim().to_owned())),
        }
    }

    /// All databases and users, because an app can create more of both.
    pub(super) async fn dump_mysql(&self, kind: Kind, id: &str) -> Result<Script> {
        let databases = format!(
            "SELECT schema_name FROM information_schema.schemata WHERE schema_name {NOT_SYSTEM}"
        );
        let databases = self.mysql_query(kind, id, &databases).await?;
        let mut arguments = vec![
            // Everything as it was at one moment, while others keep writing.
            "--single-transaction",
            "--routines",
            "--triggers",
            "--events",
            "--hex-blob",
            LARGEST_PACKET,
        ];
        let names = databases.iter().map(String::as_str);
        if kind == Kind::Mariadb {
            arguments.extend(["--system=users", "--insert-ignore"]);
            if !databases.is_empty() {
                arguments.push("--databases");
                arguments.extend(names);
            }
            let command = with_password("mariadb-dump", &arguments);
            return Ok(Box::new(self.engine.output(id, &command).await?));
        }
        // Not every version of `mysqldump` knows how to copy users.
        let (users, grants) = self.mysql_users(id).await?;
        // They come first because views and procedures belong to them, and
        // what they may do comes last because it is about tables.
        let before = stream::iter([Ok(lines(&users))]);
        let after = stream::iter([Ok(lines(&grants))]);
        if databases.is_empty() {
            return Ok(Box::new(before.chain(after)));
        }
        arguments.extend(["--set-gtid-purged=OFF", "--databases"]);
        arguments.extend(names);
        let command = with_password("mysqldump", &arguments);
        let data = self.engine.output(id, &command).await?;
        Ok(Box::new(before.chain(data).chain(after)))
    }

    /// What creates every user except the ones that a new server has, and what
    /// gives them their permissions.
    async fn mysql_users(&self, id: &str) -> Result<(Vec<String>, Vec<String>)> {
        // Roles are locked, and a user can start with one, so they go first.
        let accounts = "SELECT concat(quote(user), '@', quote(host)) FROM mysql.user
             WHERE user NOT LIKE 'mysql.%'
             AND NOT (user = 'root' AND host IN ('localhost', '%'))
             ORDER BY account_locked DESC, user, host";
        let accounts = self.mysql_query(Kind::Mysql, id, accounts).await?;
        let (mut users, mut grants) = (Vec::new(), Vec::new());
        for some in accounts.chunks(ACCOUNTS) {
            let ask = |what: &str| -> String {
                let each = some.iter().map(|account| format!("{what} {account};"));
                each.collect()
            };
            // The hash of a password has bytes that are not text.
            let create = format!(
                "SET print_identified_with_as_hex = ON; {}",
                ask("SHOW CREATE USER")
            );
            users.extend(self.mysql_query(Kind::Mysql, id, &create).await?);
            let show = ask("SHOW GRANTS FOR");
            grants.extend(self.mysql_query(Kind::Mysql, id, &show).await?);
        }
        Ok((users, grants))
    }

    pub(super) async fn load_mysql(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        // Without MYSQL_DATABASE, because the backup creates its own databases.
        let env = vec![format!("MYSQL_ROOT_PASSWORD={}", to.password)];
        let mut start = command(to.kind, to.memory_mb).unwrap_or_default();
        start.push(LARGEST_PACKET.into());
        // What the app does on a schedule must not happen here.
        start.push("--event-scheduler=OFF".into());
        let start: Vec<_> = start.iter().map(String::as_str).collect();
        let id = self
            .start_helper(to, to.folders, env, Some(&start), true)
            .await?;
        self.wait_for_database(to.kind, &id).await?;
        // The backup of MariaDB brings the password of its time. Only this
        // connection can still change it.
        let password = to.password.replace('\'', "''");
        let passwords = ["localhost", "%"]
            .map(|host| format!("ALTER USER IF EXISTS 'root'@'{host}' IDENTIFIED BY '{password}'"));
        let passwords = stream::iter([Ok(lines(&passwords))]);
        let command = with_password(client(to.kind), &["--binary-mode", LARGEST_PACKET]);
        let script = decompress(backup).chain(passwords);
        self.engine
            .feed(&id, &command, script)
            .await
            .map_err(|err| match err {
                Error::Internal(reason) => Error::Internal(reason.replace(to.password, "...")),
                err => err,
            })?;
        let tables = format!(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_type = 'BASE TABLE' AND table_schema {NOT_SYSTEM}"
        );
        let tables = self.mysql_query(to.kind, &id, &tables).await?;
        let tables = tables.first().and_then(|number| number.parse().ok());
        // Otherwise it would have to repair the data when it starts again.
        self.engine.stop(&id).await?;
        Ok(Loaded::whole(Some(count(tables.unwrap_or(0), "table"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_leaves_room_for_the_rest() {
        for (memory_mb, cache) in [(256, 64), (512, 128), (1024, 384), (4096, 1920)] {
            let expected = format!("--innodb-buffer-pool-size={cache}M");
            assert_eq!(arguments(memory_mb, Kind::Mariadb), [expected]);
        }
    }

    #[test]
    fn a_name_is_never_part_of_a_command() {
        let command = with_password("mysqldump", &["--databases", "$(reboot); `id`"]);
        assert_eq!(command[2], WITH_PASSWORD);
        assert_eq!(command.last(), Some(&"$(reboot); `id`"));
    }
}
