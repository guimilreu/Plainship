//! What is particular to MongoDB.

use axum::body::Bytes;
use futures_util::Stream;
use tokio::fs;

use super::{
    Apps,
    data::{Loaded, Target, count},
};
use crate::{
    error::{Error, Result},
    storage::decompress,
};

/// The name with which the only member of the replica set reaches itself, and
/// apps reach it.
pub(super) const HOST: &str = "PLAINSHIP_HOST";

/// A replica set of one, because only that can be copied as it was at one
/// moment, and because transactions need it. Its members would use the key to
/// trust each other. Without copies to wait for, it can stop at once.
const START: &str = r#"
umask 077
printf %s "$MONGO_INITDB_ROOT_PASSWORD" > /tmp/key
chown mongodb /tmp/key
exec docker-entrypoint.sh mongod --replSet=plainship --keyFile=/tmp/key --oplogSize=990 \
    --setParameter=shutdownTimeoutMillisForSignaledShutdown=1000
"#;

/// Ends well once it takes writes. The first time, it also starts the replica
/// set.
const CHECK: &str = r#"
const { MONGO_INITDB_ROOT_PASSWORD: password, PLAINSHIP_HOST: host } = process.env
if (password) db.getSiblingDB('admin').auth('root', password)
if (host) {
  try {
    rs.status()
  } catch (err) {
    if (err.codeName !== 'NotYetInitialized') throw err
    rs.initiate({ _id: 'plainship', members: [{ _id: 0, host: `${host}:27017` }] })
  }
}
quit(db.hello().isWritablePrimary ? 0 : 1)
"#;

/// The password goes through a file that only this program sees, and not
/// through the list of processes.
const DUMP: &str = r#"
exec mongodump --config=/dev/fd/3 --archive --oplog 3<<END
uri: "mongodb://root:$MONGO_INITDB_ROOT_PASSWORD@127.0.0.1/?authSource=admin"
END
"#;

const SET_PASSWORD: &str = r#"
const admin = db.getSiblingDB('admin')
const pwd = process.env.NEW_PASSWORD
if (admin.getUser('root')) admin.updateUser('root', { pwd })
else admin.createUser({ user: 'root', pwd, roles: ['root'] })
"#;

pub(super) fn command() -> Vec<String> {
    vec!["sh".into(), "-c".into(), START.into()]
}

fn shell(script: &str) -> [&str; 6] {
    // While it prepares the data for the first time, MongoDB only listens on
    // 127.0.0.1, and after that on every address of the container.
    let host = "--host=127.0.0.2";
    ["mongosh", "--quiet", "--norc", host, "--eval", script]
}

/// Without these instructions, MongoDB ends as soon as it starts.
pub(super) async fn refuse_old_processor() -> Result<()> {
    // Only Linux has it, and only there is this the computer that Docker uses.
    let Ok(info) = fs::read_to_string("/proc/cpuinfo").await else {
        return Ok(());
    };
    match missing(std::env::consts::ARCH, &info) {
        None => Ok(()),
        Some(what) => Err(Error::Invalid(format!(
            "MongoDB cannot run on this server, because its processor does not have {what}. If \
             it is a virtual server, its provider may be able to turn that on. Every other \
             database here works without it."
        ))),
    }
}

/// What MongoDB needs and a processor does not have.
fn missing(arch: &str, info: &str) -> Option<&'static str> {
    let (field, any, what): (_, &[&str], _) = match arch {
        "x86_64" => ("flags", &["avx"], "AVX"),
        // None of them is needed, but every processor since ARMv8.2 has some.
        "aarch64" => (
            "Features",
            &[
                "fphp", "dcpop", "sha3", "sm3", "sm4", "asimddp", "sha512", "sve",
            ],
            "ARMv8.2",
        ),
        _ => return None,
    };
    let mut known = info.lines().filter_map(|line| {
        let (name, values) = line.split_once(':')?;
        (name.trim() == field).then_some(values)
    });
    let values = known.next()?;
    let has = values.split_whitespace().any(|value| any.contains(&value));
    (!has).then_some(what)
}

/// The number of documents, from the last line of `mongorestore`.
fn documents(printed: &str) -> Option<i64> {
    let (before, _) = printed.rsplit_once(" document(s) restored successfully")?;
    before.split_whitespace().last()?.parse().ok()
}

impl Apps {
    pub(super) async fn mongo_answers(&self, id: &str) -> Result<bool> {
        Ok(self.engine.exec(id, &shell(CHECK)).await?.0 == 0)
    }

    pub(super) async fn dump_mongo(
        &self,
        id: &str,
    ) -> Result<impl Stream<Item = Result<Bytes>> + Send + Unpin + use<>> {
        self.engine.output(id, &["sh", "-c", DUMP]).await
    }

    pub(super) async fn load_mongo(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        // It asks for no password, and nobody can reach it. With one, not even
        // `root` could replay the changes that were made during the backup.
        let env = vec![format!("NEW_PASSWORD={}", to.password)];
        let id = self.start_helper(to, to.folders, env, None, true).await?;
        self.wait_for_database(to.kind, &id).await?;
        let command = [
            "mongorestore",
            "--archive",
            "--oplogReplay",
            "--stopOnError",
        ];
        let printed = self.engine.feed(&id, &command, decompress(backup)).await?;
        // Its memory is full of what it loaded, and the shell needs some too.
        self.engine.stop(&id).await?;
        self.engine.start(&id).await?;
        self.wait_for_database(to.kind, &id).await?;
        // The backup brought the password of its time.
        if self.engine.exec(&id, &shell(SET_PASSWORD)).await?.0 != 0 {
            // The reason could repeat the password.
            return Err(Error::Internal(
                "The restored database did not take its password.".into(),
            ));
        }
        self.engine.stop(&id).await?;
        let contents = documents(&printed).map(|number| count(number, "document"));
        Ok(Loaded::whole(contents))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_processor_is_noticed() {
        let new = "processor\t: 0\nflags\t\t: fpu sse4_2 avx avx2\n";
        let old = "processor\t: 0\nflags\t\t: fpu sse4_2 avx_like\n";
        assert_eq!(missing("x86_64", new), None);
        assert_eq!(missing("x86_64", old), Some("AVX"));
        let pi = "Features\t: fp asimd evtstrm crc32 cpuid\n";
        assert_eq!(missing("aarch64", pi), Some("ARMv8.2"));
        let graviton = "Features\t: fp asimd fphp asimddp\n";
        assert_eq!(missing("aarch64", graviton), None);
        // Better to try than to refuse without knowing.
        assert_eq!(missing("x86_64", ""), None);
    }

    #[test]
    fn documents_are_counted() {
        let printed = "done\n2026-12-25T02:33:19.264+0000\t50001 document(s) restored \
                       successfully. 0 document(s) failed to restore.\n";
        assert_eq!(documents(printed), Some(50001));
        assert_eq!(documents("Failed: no"), None);
    }
}
