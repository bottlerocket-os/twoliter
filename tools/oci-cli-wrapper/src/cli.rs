use snafu::{ensure, ResultExt};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::process::Command;

use crate::{error, Result};

#[derive(Debug)]
pub(crate) struct CommandLine {
    pub(crate) path: PathBuf,
}

impl CommandLine {
    pub(crate) async fn output(&self, args: &[&str], error_msg: String) -> Result<Vec<u8>> {
        self.output_with_env(args, &HashMap::new(), &[], error_msg)
            .await
    }

    /// Like `output`, but clears the inherited variables named in `env_remove`, then sets `env`.
    pub(crate) async fn output_with_env(
        &self,
        args: &[&str],
        env: &HashMap<&str, &str>,
        env_remove: &[&str],
        error_msg: String,
    ) -> Result<Vec<u8>> {
        let debug_cmd = [
            vec![format!("{}", self.path.display())],
            args.iter()
                .map(|arg| format!("'{arg}'"))
                .collect::<Vec<_>>(),
        ]
        .concat()
        .join(", ");

        log::debug!("Executing [{debug_cmd}]",);
        let mut cmd = Command::new(&self.path);
        cmd.args(args);
        for key in env_remove {
            cmd.env_remove(key);
        }
        for (key, val) in env {
            cmd.env(key, val);
        }
        let output = cmd
            .output()
            .await
            .context(error::CommandFailedSnafu { message: error_msg })?;

        ensure!(
            output.status.success(),
            error::OperationFailedSnafu {
                message: format!(
                    "[{debug_cmd}]: status: {} stderr: {} stdout: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr),
                    String::from_utf8_lossy(&output.stdout)
                ),
                program: self.path.clone(),
                args: args.iter().map(|x| x.to_string()).collect::<Vec<_>>()
            }
        );

        log::debug!(
            "[{debug_cmd}] stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        log::debug!(
            "[{debug_cmd}] stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        Ok(output.stdout)
    }

    pub(crate) async fn spawn(&self, args: &[&str], error_msg: String) -> Result<()> {
        log::debug!(
            "Executing '{}' with args [{}]",
            self.path.display(),
            args.iter()
                .map(|arg| format!("'{arg}'"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let status = Command::new(&self.path)
            .args(args)
            .spawn()
            .context(error::CommandFailedSnafu {
                message: error_msg.clone(),
            })?
            .wait()
            .await
            .context(error::CommandFailedSnafu {
                message: error_msg.clone(),
            })?;
        ensure!(
            status.success(),
            error::OperationFailedSnafu {
                message: error_msg.clone(),
                program: self.path.clone(),
                args: args.iter().map(|x| x.to_string()).collect::<Vec<_>>()
            }
        );
        Ok(())
    }
}
