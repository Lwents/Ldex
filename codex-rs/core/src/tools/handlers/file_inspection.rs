use super::ToolEnvironmentArgs;
use super::function_tool_environment;
use super::parse_arguments;
use super::selected_executor;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_exec_server::GetMetadataOptions;
use codex_exec_server::ReadFileOptions;
use codex_exec_server::WalkEntryKind;
use codex_exec_server::WalkOptions;
use codex_file_system::ExecutorFileSystem;
use codex_file_system::FileSystemSandboxContext;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_path_uri::PathUri;
use regex_lite::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;

const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SEARCH_BYTES: u64 = 32 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 24 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum FileInspectionTool {
    Read,
    Search,
    List,
}

pub(crate) struct FileInspectionHandler {
    tool: FileInspectionTool,
    environment_id_description: Option<&'static str>,
}

impl FileInspectionTool {
    pub(crate) const ALL: [Self; 3] = [Self::Read, Self::Search, Self::List];

    pub(crate) fn with_environment_description(
        self,
        environment_id_description: Option<&'static str>,
    ) -> FileInspectionHandler {
        FileInspectionHandler {
            tool: self,
            environment_id_description,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Read => "read_file",
            Self::Search => "grep_search",
            Self::List => "list_files",
        }
    }
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    start_line: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SearchArgs {
    path: Option<String>,
    pattern: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ListArgs {
    path: Option<String>,
    limit: Option<usize>,
    max_depth: Option<usize>,
}

impl ToolExecutor<ToolInvocation> for FileInspectionHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(self.tool.name())
    }

    fn spec(&self) -> ToolSpec {
        let string = |description: &str| JsonSchema::string(Some(description.into()));
        let integer = |description: &str| JsonSchema::integer(Some(description.into()));
        let mut properties = BTreeMap::from([(
            "path".into(),
            string("Absolute path or path relative to the environment working directory."),
        )]);
        let (description, required) = match self.tool {
            FileInspectionTool::Read => {
                properties.insert(
                    "start_line".into(),
                    integer("First line (1-based, default 1)."),
                );
                properties.insert(
                    "limit".into(),
                    integer("Maximum lines (default 300, max 1000)."),
                );
                ("Read a UTF-8 text file with line numbers.", "path")
            }
            FileInspectionTool::Search => {
                properties.insert(
                    "pattern".into(),
                    string("Case-sensitive regular expression."),
                );
                properties.insert(
                    "limit".into(),
                    integer("Maximum matching lines (default 100, max 500)."),
                );
                (
                    "Search a text file or directory for matching lines. Defaults to the working directory. Returns paths and line numbers.",
                    "pattern",
                )
            }
            FileInspectionTool::List => {
                properties.insert(
                    "max_depth".into(),
                    integer("Directory depth (default 4, max 32)."),
                );
                properties.insert(
                    "limit".into(),
                    integer("Maximum entries (default 200, max 1000)."),
                );
                (
                    "List files and directories below a path. Defaults to the working directory.",
                    "",
                )
            }
        };
        if let Some(description) = self.environment_id_description {
            properties.insert("environment_id".into(), string(description));
        }
        let required = if required.is_empty() {
            Vec::new()
        } else {
            vec![required.into()]
        };
        ToolSpec::Function(ResponsesApiTool {
            name: self.tool.name().into(),
            description: description.into(),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(properties, Some(required), Some(false.into())),
            output_schema: None,
        })
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async move {
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(tool_error("expected function arguments"));
            };
            let environment = selected_executor(
                &invocation.environments,
                &invocation.step_context.environments,
            )?;
            let filesystem = environment.environment().get_filesystem();
            let sandbox = environment.sandbox_context(/*additional_permissions*/ None);
            let files = FileInspection {
                filesystem: filesystem.as_ref(),
                cwd: environment.cwd(),
                sandbox: &sandbox,
            };
            let output = match self.tool {
                FileInspectionTool::Read => files.read(parse_arguments(arguments)?).await?,
                FileInspectionTool::Search => files.search(parse_arguments(arguments)?).await?,
                FileInspectionTool::List => files.list(parse_arguments(arguments)?).await?,
            };
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                output,
                Some(true),
            )))
        })
    }
}

impl CoreToolRuntime for FileInspectionHandler {
    fn environments_for_input(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        function_tool_environment(invocation, |args: ToolEnvironmentArgs| args.environment_id)
    }
}

struct FileInspection<'a> {
    filesystem: &'a dyn ExecutorFileSystem,
    cwd: &'a PathUri,
    sandbox: &'a FileSystemSandboxContext,
}

impl FileInspection<'_> {
    fn resolve(&self, path: &str) -> Result<PathUri, FunctionCallError> {
        self.cwd
            .join(path)
            .map_err(|err| tool_error(format!("invalid path `{path}`: {err}")))
    }

    async fn read(&self, args: ReadArgs) -> Result<String, FunctionCallError> {
        let path = self.resolve(&args.path)?;
        let start = bounded("start_line", args.start_line, 1, usize::MAX)?;
        let limit = bounded("limit", args.limit, 300, 1000)?;
        let metadata = self
            .filesystem
            .get_metadata(&path, GetMetadataOptions::default(), Some(self.sandbox))
            .await
            .map_err(|err| path_error(&path, err))?;
        if !metadata.is_file || metadata.size > MAX_READ_BYTES {
            return Err(path_error(
                &path,
                "expected a regular text file of at most 8 MiB",
            ));
        }
        let bytes = self
            .filesystem
            .read_file(&path, ReadFileOptions::default(), Some(self.sandbox))
            .await
            .map_err(|err| path_error(&path, err))?;
        let content = text_content(&bytes)
            .ok_or_else(|| path_error(&path, "expected a UTF-8 text file of at most 8 MiB"))?;
        Ok(numbered_lines(content, start, limit))
    }

    async fn list(&self, args: ListArgs) -> Result<String, FunctionCallError> {
        let path = self.resolve(args.path.as_deref().unwrap_or("."))?;
        let limit = bounded("limit", args.limit, 200, 1000)?;
        let depth = bounded("max_depth", args.max_depth, 4, 32)?;
        let walk = self.walk(&path, depth, limit + 1).await?;
        let mut output = String::new();
        let mut truncated = walk.truncated;
        for (index, entry) in walk.entries.into_iter().enumerate() {
            let display = display_path(&entry.path, &path);
            let suffix = if entry.kind == WalkEntryKind::Directory {
                "/"
            } else {
                ""
            };
            if index == limit || !push_line(&mut output, &format!("{display}{suffix}")) {
                truncated = true;
                break;
            }
        }
        Ok(append_status(
            output,
            truncated,
            walk.errors.len(),
            "No entries.",
        ))
    }

    async fn search(&self, args: SearchArgs) -> Result<String, FunctionCallError> {
        let path = self.resolve(args.path.as_deref().unwrap_or("."))?;
        let limit = bounded("limit", args.limit, 100, 500)?;
        if args.pattern.len() > 4096 {
            return Err(tool_error("pattern must be at most 4096 bytes"));
        }
        let pattern = Regex::new(&args.pattern)
            .map_err(|err| tool_error(format!("invalid regular expression: {err}")))?;
        let metadata = self
            .filesystem
            .get_metadata(&path, GetMetadataOptions::default(), Some(self.sandbox))
            .await
            .map_err(|err| path_error(&path, err))?;
        let (paths, mut truncated, mut skipped) = if metadata.is_directory {
            let walk = self.walk(&path, 32, 10_000).await?;
            (
                walk.entries
                    .into_iter()
                    .filter(|entry| entry.kind == WalkEntryKind::File)
                    .map(|entry| entry.path)
                    .collect(),
                walk.truncated,
                walk.errors.len(),
            )
        } else if metadata.is_file {
            (vec![path], false, 0)
        } else {
            return Err(path_error(&path, "expected a regular file or directory"));
        };
        let mut output = String::new();
        let mut matches = 0;
        let mut bytes_read = 0;
        'files: for file in paths {
            let options = GetMetadataOptions {
                follow_symlinks: false,
            };
            let Ok(metadata) = self
                .filesystem
                .get_metadata(&file, options, Some(self.sandbox))
                .await
            else {
                skipped += 1;
                continue;
            };
            if !metadata.is_file || metadata.is_symlink || metadata.size > MAX_READ_BYTES {
                skipped += 1;
                continue;
            }
            if bytes_read + metadata.size > MAX_SEARCH_BYTES {
                truncated = true;
                break;
            }
            let options = ReadFileOptions {
                follow_symlinks: false,
            };
            let Ok(bytes) = self
                .filesystem
                .read_file(&file, options, Some(self.sandbox))
                .await
            else {
                skipped += 1;
                continue;
            };
            bytes_read += bytes.len() as u64;
            if bytes_read > MAX_SEARCH_BYTES {
                truncated = true;
                break;
            }
            let Some(content) = text_content(&bytes) else {
                continue;
            };
            let display = display_path(&file, self.cwd);
            for (index, line) in content.lines().enumerate() {
                if pattern.is_match(line) {
                    if matches == limit
                        || !push_line(&mut output, &format!("{display}:{}:{line}", index + 1))
                    {
                        truncated = true;
                        break 'files;
                    }
                    matches += 1;
                }
            }
        }
        Ok(append_status(output, truncated, skipped, "No matches."))
    }

    async fn walk(
        &self,
        path: &PathUri,
        max_depth: usize,
        max_entries: usize,
    ) -> Result<codex_exec_server::WalkOutcome, FunctionCallError> {
        let options = WalkOptions {
            max_depth,
            max_directories: 2000,
            max_entries,
            follow_directory_symlinks: false,
            prune_hidden_directories: true,
        };
        self.filesystem
            .walk(path, options, Some(self.sandbox))
            .await
            .map_err(|err| path_error(path, err))
    }
}

fn tool_error(message: impl Into<String>) -> FunctionCallError {
    FunctionCallError::RespondToModel(message.into())
}

fn path_error(path: &PathUri, error: impl std::fmt::Display) -> FunctionCallError {
    tool_error(format!("{}: {error}", path.inferred_native_path_string()))
}

fn bounded(
    name: &str,
    value: Option<usize>,
    default: usize,
    max: usize,
) -> Result<usize, FunctionCallError> {
    let value = value.unwrap_or(default);
    if !(1..=max).contains(&value) {
        return Err(tool_error(format!("{name} must be between 1 and {max}")));
    }
    Ok(value)
}

fn text_content(bytes: &[u8]) -> Option<&str> {
    if bytes.len() as u64 > MAX_READ_BYTES || bytes.contains(&0) {
        return None;
    }
    let content = std::str::from_utf8(bytes).ok()?;
    Some(content.trim_start_matches('\u{feff}'))
}

fn display_path(path: &PathUri, base: &PathUri) -> String {
    path.relative_path_from(base)
        .unwrap_or_else(|| path.inferred_native_path_string())
}

fn numbered_lines(content: &str, start: usize, limit: usize) -> String {
    let mut output = String::new();
    let mut lines = content.lines().enumerate().skip(start - 1).peekable();
    for _ in 0..limit {
        let Some((index, line)) = lines.next() else {
            break;
        };
        let first = output.is_empty();
        if !push_line(&mut output, &format!("{}: {line}", index + 1)) {
            if first {
                output.push_str("[Line truncated.]\n");
            }
            let next = index + 1 + usize::from(first);
            output.push_str(&format!("[Continue with start_line {next}.]"));
            return output;
        }
    }
    if let Some((index, _)) = lines.peek() {
        output.push_str(&format!("[Continue with start_line {}.]", index + 1));
    } else if output.is_empty() {
        output.push_str("No lines in the requested range.");
    }
    output
}

fn push_line(output: &mut String, line: &str) -> bool {
    let available = MAX_OUTPUT_BYTES.saturating_sub(output.len());
    if line.len() >= available {
        if output.is_empty() && available > 1 {
            output.push_str(&line[..line.floor_char_boundary(available - 1)]);
            output.push('\n');
        }
        return false;
    }
    output.push_str(line);
    output.push('\n');
    true
}

fn append_status(mut output: String, truncated: bool, skipped: usize, empty: &str) -> String {
    if output.is_empty() {
        output.push_str(empty);
        output.push('\n');
    }
    if skipped > 0 {
        output.push_str(&format!(
            "[Skipped {skipped} inaccessible or oversized entries.]\n"
        ));
    }
    if truncated {
        output.push_str("[Results truncated. Narrow the path or increase the result limit.]");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::make_session_and_context;

    #[tokio::test]
    async fn file_inspection_uses_executor_for_read_search_and_list() {
        let (_session, turn) = make_session_and_context().await;
        let environment = turn
            .initial_environments
            .resolve_env(None)
            .expect("executor");
        let filesystem = environment.environment().get_filesystem();
        let tmp = tempfile::tempdir().expect("temp directory");
        std::fs::create_dir(tmp.path().join("nested")).expect("create subdirectory");
        std::fs::write(
            tmp.path().join("nested").join("sample.txt"),
            "first\r\nneedle\r\nlast\r\n",
        )
        .expect("write fixture");
        let cwd = PathUri::from_host_native_path(tmp.path()).expect("cwd");
        let sandbox = FileSystemSandboxContext::from_permission_profile(
            codex_protocol::models::PermissionProfile::Disabled,
            cwd.clone(),
        );
        let files = FileInspection {
            filesystem: filesystem.as_ref(),
            cwd: &cwd,
            sandbox: &sandbox,
        };
        assert_eq!(
            files
                .read(ReadArgs {
                    path: "nested/sample.txt".into(),
                    start_line: Some(2),
                    limit: Some(1)
                })
                .await
                .expect("read lines"),
            "2: needle\n[Continue with start_line 3.]",
        );
        let matches = files
            .search(SearchArgs {
                path: None,
                pattern: "^needle$".into(),
                limit: None,
            })
            .await
            .expect("search files")
            .replace('\\', "/");
        assert_eq!(matches, "nested/sample.txt:2:needle\n");
        let listing = files
            .list(ListArgs {
                path: None,
                limit: None,
                max_depth: None,
            })
            .await
            .expect("list files")
            .replace('\\', "/");
        assert!(listing.lines().any(|line| line == "nested/"));
        assert!(listing.lines().any(|line| line == "nested/sample.txt"));
    }
}
