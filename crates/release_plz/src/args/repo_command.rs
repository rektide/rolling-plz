use rolling_plz_core::RepoUrl;

use crate::config::Config;

use super::manifest_command::ManifestCommand;

/// Command that acts on a repo.
pub trait RepoCommand: ManifestCommand {
    fn repo_url(&self) -> Option<&str>;

    fn git_remote(&self) -> Option<&str> {
        None
    }

    fn get_repo_url(&self, config: &Config) -> anyhow::Result<RepoUrl> {
        if let Some(url) = &self.user_repo_url(config) {
            RepoUrl::new(url)
        } else {
            let manifest_path = self.manifest_path();
            let project_dir = rolling_plz_core::manifest_dir(&manifest_path)?;
            rolling_plz_core::jj::repo_url_from_dir(project_dir, self.user_git_remote(config))
        }
    }

    /// Repo url specified by user
    fn user_repo_url<'a>(&'a self, config: &'a Config) -> Option<&'a str> {
        self.repo_url()
            .or_else(|| config.workspace.repo_url.as_ref().map(url::Url::as_str))
    }

    /// Git remote name specified by user (CLI overrides config)
    fn user_git_remote<'a>(&'a self, config: &'a Config) -> Option<&'a str> {
        self.git_remote().or(config.workspace.git_remote.as_deref())
    }
}
