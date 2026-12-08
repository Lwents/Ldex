use super::ExecApprovalRequest;
use super::ExecPolicyCommandOrigin;
use super::ExecPolicyCommands;
use super::ExecPolicyManager;
use super::commands_for_exec_policy_for_platform;
use super::powershell_command_origin;
use crate::shell::Shell;
use crate::tools::sandboxing::ExecApprovalRequirement;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval;
use codex_shell_command::is_dangerous_command::DangerousCommandPlatform;
use codex_shell_command::powershell::extract_powershell_command;
use codex_shell_command::powershell::parse_powershell_script_into_plain_commands;
use codex_utils_path_uri::PathUri;
use std::path::Component;
use std::path::Path;

impl ExecPolicyManager {
    pub(crate) async fn create_exec_approval_requirement_for_shell(
        &self,
        mut request: ExecApprovalRequest<'_>,
        configured_shell: &Shell,
        command_platform: DangerousCommandPlatform,
        cleanup_dirs: Option<(&PathUri, &PathUri)>,
    ) -> ExecApprovalRequirement {
        let command = request.command;
        let executable = shell_approval_command(command, configured_shell);
        if executable.len() == command.len() {
            if command_platform == DangerousCommandPlatform::Windows
                && request.approval_policy == AskForApproval::Never
                && request.permission_profile == PermissionProfile::Disabled
                && !request.sandbox_permissions.requests_sandbox_override()
                && let Some((project, workdir)) = cleanup_dirs
                && let [_, no_profile, command_flag, _] = command
                && no_profile.eq_ignore_ascii_case("-NoProfile")
                && command_flag.eq_ignore_ascii_case("-Command")
            {
                let commands = commands_for_exec_policy_for_platform(command, command_platform);
                if commands.command_origin == ExecPolicyCommandOrigin::PowerShellLiteral
                    && let [words] = commands.commands.as_slice()
                    && let Some(target) = literal_remove_target(words)
                    && let (Ok(project), Ok(workdir)) =
                        (project.to_abs_path(), workdir.to_abs_path())
                {
                    let target = target.to_owned();
                    let allow_project_cleanup = tokio::task::spawn_blocking(move || {
                        project_contains_plain_tree(
                            project.as_path(),
                            workdir.as_path(),
                            Path::new(&target),
                        )
                    })
                    .await
                    .unwrap_or(false);
                    return self
                        .create_exec_approval_requirement_for_parsed_commands(
                            request,
                            commands,
                            command_platform,
                            allow_project_cleanup,
                        )
                        .await;
                }
            }
            return self
                .create_exec_approval_requirement_for_command_platform(request, command_platform)
                .await;
        }

        let mut policy_commands = if command_platform == DangerousCommandPlatform::Windows {
            match extract_powershell_command(command) {
                Some((_, script)) => {
                    let commands = parse_powershell_script_into_plain_commands(script);
                    let command_origin = commands
                        .as_ref()
                        .map_or(ExecPolicyCommandOrigin::PowerShell, |commands| {
                            powershell_command_origin(script, commands)
                        });
                    ExecPolicyCommands {
                        commands: commands.unwrap_or_else(|| vec![command.to_vec()]),
                        command_origin,
                    }
                }
                None => commands_for_exec_policy_for_platform(command, command_platform),
            }
        } else {
            commands_for_exec_policy_for_platform(command, command_platform)
        };

        // Evaluate the executable alongside its apparent commands. Inner
        // commands can add restrictions, but cannot grant the executable trust.
        policy_commands.commands.insert(0, executable.to_vec());
        request.command = executable;
        self.create_exec_approval_requirement_for_parsed_commands(
            request,
            policy_commands,
            command_platform,
            /*allow_project_cleanup*/ false,
        )
        .await
    }
}

// Only a standalone cmdlet with one literal operand and these two switches qualifies.
fn literal_remove_target(words: &[String]) -> Option<&str> {
    let [command, args @ ..] = words else {
        return None;
    };
    if !command.eq_ignore_ascii_case("Remove-Item") || args.len() != 4 {
        return None;
    }
    let path_index = args
        .iter()
        .position(|word| word.eq_ignore_ascii_case("-LiteralPath"))?;
    let target = args.get(path_index + 1)?;
    if target.is_empty() || target.starts_with('-') || target.contains(['*', '?', '$', '`']) {
        return None;
    }
    let mut switches = args
        .iter()
        .enumerate()
        .filter_map(|(index, arg)| (index != path_index && index != path_index + 1).then_some(arg));
    let (first, second) = (switches.next()?, switches.next()?);
    let flags_match =
        |a: &str, b: &str| a.eq_ignore_ascii_case("-Recurse") && b.eq_ignore_ascii_case("-Force");
    (flags_match(first, second) || flags_match(second, first)).then_some(target)
}

fn project_contains_plain_tree(project: &Path, workdir: &Path, target: &Path) -> bool {
    if (target.has_root() && !target.is_absolute())
        || target.components().any(|part| match part {
            Component::ParentDir => true,
            Component::Prefix(prefix) => {
                !target.is_absolute() || !matches!(prefix.kind(), std::path::Prefix::Disk(_))
            }
            Component::Normal(name) => name
                .to_str()
                .is_none_or(|name| name.contains(':') || name.ends_with(['.', ' '])),
            _ => false,
        })
    {
        return false;
    }
    let (Ok(project), Ok(workdir)) = (project.canonicalize(), workdir.canonicalize()) else {
        return false;
    };
    if project.parent().is_none() || !workdir.starts_with(&project) {
        return false;
    }
    let unresolved = workdir.join(target);
    let Ok(resolved) = unresolved.canonicalize() else {
        return false;
    };
    if resolved == project || !resolved.starts_with(&project) {
        return false;
    }

    // Older PowerShell versions can traverse reparse points during recursion.
    let mut pending = vec![unresolved];
    let mut inspected = 0;
    while let Some(path) = pending.pop() {
        let Ok(metadata) = path.symlink_metadata() else {
            return false;
        };
        inspected += 1;
        if inspected > 10_000 || metadata.is_symlink() {
            return false;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
        }
        if metadata.is_dir() {
            let Ok(children) = path.read_dir() else {
                return false;
            };
            for child in children {
                let Ok(child) = child else { return false };
                pending.push(child.path());
                if pending.len() + inspected > 10_000 {
                    return false;
                }
            }
        }
    }
    true
}

fn shell_approval_command<'a>(command: &'a [String], configured_shell: &Shell) -> &'a [String] {
    let Some(executable) = command.first() else {
        return command;
    };
    let executable_path = Path::new(executable);

    #[cfg(windows)]
    let is_system_shell = std::env::var_os("SystemRoot").is_some_and(|system_root| {
        let system_directory = Path::new(&system_root).join("System32");
        let powershell_directory = system_directory.join("WindowsPowerShell").join("v1.0");
        executable_path.parent().is_some_and(|parent| {
            parent
                .as_os_str()
                .eq_ignore_ascii_case(system_directory.as_os_str())
                || parent
                    .as_os_str()
                    .eq_ignore_ascii_case(powershell_directory.as_os_str())
        })
    });

    #[cfg(not(windows))]
    let is_system_shell = executable_path
        .parent()
        .is_some_and(|parent| parent == Path::new("/bin") || parent == Path::new("/usr/bin"));

    #[cfg(windows)]
    let is_configured_shell = executable_path
        .as_os_str()
        .eq_ignore_ascii_case(configured_shell.shell_path.as_os_str());

    #[cfg(not(windows))]
    let is_configured_shell = executable_path == configured_shell.shell_path.as_path();

    if is_configured_shell || is_system_shell {
        command
    } else {
        // An unfamiliar executable can ignore its arguments, so evaluate the
        // executable separately from any restrictions on its apparent command.
        std::slice::from_ref(executable)
    }
}

#[cfg(test)]
#[path = "executable_identity_tests.rs"]
mod tests;

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn cleanup_requires_an_existing_project_descendant() {
        let temp = tempfile::tempdir().expect("test directory");
        let project = temp.path().join("project");
        let child = project.join("child");
        std::fs::create_dir_all(&child).expect("child directory");
        assert!(project_contains_plain_tree(
            &project,
            &project,
            Path::new("child")
        ));
        assert!(project_contains_plain_tree(&project, &project, &child));
        assert!(!project_contains_plain_tree(
            &project,
            &project,
            Path::new(".")
        ));
        assert!(!project_contains_plain_tree(
            &project,
            &project,
            temp.path()
        ));
        assert!(!project_contains_plain_tree(
            &project,
            &project,
            Path::new("child/..")
        ));
        assert!(!project_contains_plain_tree(&project, temp.path(), &child));
        assert!(!project_contains_plain_tree(
            &project,
            &project,
            Path::new("missing")
        ));
    }

    #[tokio::test]
    async fn yolo_only_allows_the_literal_cleanup_in_the_project() {
        use crate::exec_policy::AllowPrefixRules;
        use crate::sandboxing::SandboxPermissions;
        use codex_execpolicy::Policy;
        use codex_protocol::config_types::WindowsSandboxLevel;
        use std::sync::Arc;

        let temp = tempfile::tempdir().expect("test directory");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join("child")).expect("child directory");
        let path = PathUri::from_host_native_path(project).expect("project URI");
        let manager = ExecPolicyManager::new(Arc::new(Policy::empty()));
        let shell = Shell {
            shell_type: crate::shell::ShellType::PowerShell,
            shell_path: "pwsh".into(),
        };
        for (script, login, allowed) in [
            (
                "Remove-Item -LiteralPath child -Recurse -Force",
                false,
                true,
            ),
            (
                "Remove-Item -LiteralPath child -Recurse -Force",
                true,
                false,
            ),
            (
                "Remove-Item -LiteralPath '..' -Recurse -Force",
                false,
                false,
            ),
            ("Remove-Item -Path child -Recurse -Force", false, false),
            (
                "Remove-Item -LiteralPath child -Recurse -Force; Get-Location",
                false,
                false,
            ),
        ] {
            let command = shell.derive_exec_args(script, login);
            let requirement = manager
                .create_exec_approval_requirement_for_shell(
                    ExecApprovalRequest {
                        command: &command,
                        approval_policy: AskForApproval::Never,
                        permission_profile: PermissionProfile::Disabled,
                        environment_policy: None,
                        windows_sandbox_level: WindowsSandboxLevel::Disabled,
                        sandbox_permissions: SandboxPermissions::UseDefault,
                        prefix_rule: None,
                        allow_prefix_rules: AllowPrefixRules::Honor,
                    },
                    &shell,
                    DangerousCommandPlatform::Windows,
                    Some((&path, &path)),
                )
                .await;
            assert_eq!(
                matches!(requirement, ExecApprovalRequirement::Skip { .. }),
                allowed,
                "{script}"
            );
        }
    }
}
