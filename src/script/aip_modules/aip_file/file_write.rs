//! Defines file writing functions for the `aip.file` Lua module.
//!
//! ---
//!
//! ## Lua API
//!
//! The `aip.file` module exposes helper functions that allow Lua scripts to
//! interact with the file-system in a workspace-aware and pack-aware manner.
//! This module specifically contains the write operations.
//!
//! ### Functions
//!
//! - `aip.file.save(rel_path: string, content: string, options?: SaveOptions) : FileInfo`
//! - `aip.file.copy(src_path: string, dest_path: string, options?: {overwrite?: boolean}) : FileInfo`
//! - `aip.file.move(src_path: string, dest_path: string, options?: {overwrite?: boolean}) : FileInfo`
//! - `aip.file.append(rel_path: string, content: string)       : FileInfo`
//! - `aip.file.ensure_exists(path: string, content?, options?)  : FileInfo`
//! - `aip.file.ensure_dir(path: string)                         : boolean`

use crate::Error;
use crate::dir_context::PathResolver;
use crate::hub::get_hub;
use crate::runtime::Runtime;
use crate::script::aip_modules::support::{check_access_delete, check_access_write, process_path_reference};
use crate::support::files::safer_trash_file;
use crate::support::text::{ensure_single_trailing_newline, trim_end_if_needed, trim_start_if_needed};
use crate::types::{FileInfo, FileOverOptions, SaveOptions};
use mlua::{FromLua, IntoLua, Lua, Value};
use simple_fs::ensure_file_dir;
use std::fs::{File, write};
use std::io::Write;

/// ## Lua Documentation
///
/// Saves string content to a file, returning a [`FileInfo`] object.
///
/// ```lua
/// -- API Signature
/// aip.file.save(rel_path: string, content: string, options?: SaveOptions): FileInfo
/// ```
///
/// Writes the provided `content` string to the file specified by `rel_path`.
/// The path is resolved relative to the workspace root. If the file exists, it will be overwritten.
/// If the directory structure does not exist, it will be created.
///
/// **Important Security Note:** For security reasons, this function currently restricts saving files
/// outside the workspace directory (`./`) or the shared base directory (`~/.aipack-base/`).
///
/// ### Arguments
///
/// - `rel_path: string` - The path to the file where the content should be saved, relative to the workspace root.
/// - `content: string`  - The string content to write to the file.
/// - `options: SaveOptions` (optional) - Options to pre-process content before saving:
///   - `trim_start?: boolean`: If true, remove leading whitespace.
///   - `trim_end?: boolean`: If true, remove trailing whitespace.
///   - `single_trailing_newline?: boolean`: If true, ensure exactly one trailing newline.
///
/// ### Returns
///
/// - `FileInfo`: A [`FileInfo`] object for the saved file.
///
/// ### Example
///
/// ```lua
/// -- Save documentation to a file in the 'docs' directory
/// aip.file.save("docs/new_feature.md", "# New Feature\n\nDetails about the feature.")
///
/// -- Overwrite an existing file, applying trimming
/// aip.file.save("config.txt", "  new_setting=true  \n", {trim_start = true, trim_end = true})
/// ```
///
/// ### Error
///
/// Returns an error if:
/// - The path attempts to write outside the allowed workspace or base directories.
/// - The directory structure cannot be created.
/// - The file cannot be written due to permissions or other I/O errors.
/// - The operation requires a workspace context, but none is found.
///
/// ```ts
/// {
///   error: string // Error message (e.g., save file protection, permission denied, ...)
/// }
/// ```
pub(super) fn file_save(
	lua: &Lua,
	runtime: &Runtime,
	rel_path: String,
	mut content: String,
	options: Option<SaveOptions>,
) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let full_path = dir_context.resolve_path(runtime.session(), (&rel_path).into(), PathResolver::WksDir, None)?;

	let lock_handle = runtime.file_write_manager().lock_for_path(&full_path);
	let _guard = lock_handle.lock();

	// Apply options if present
	if let Some(opts) = options
		&& !opts.is_empty()
	{
		// 1. Apply trimming
		if opts.should_trim_start() {
			content = trim_start_if_needed(content);
		}
		if opts.should_trim_end() {
			content = trim_end_if_needed(content);
		}

		// 2. Ensure single trailing newline
		if opts.should_single_trailing_newline() {
			content = ensure_single_trailing_newline(content);
		}
	}

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.save requires a aipack workspace setup")?;

	check_access_write(&full_path, wks_dir)?;

	ensure_file_dir(&full_path).map_err(Error::from)?;

	write(&full_path, content).map_err(|err| Error::custom(format!("Fail to save file {rel_path}.\nCause {err}")))?;

	let rel_path = full_path.diff(wks_dir).unwrap_or_else(|| full_path.clone());
	get_hub().publish_sync(format!("-> Lua aip.file.save called on: {rel_path}"));

	let file_info = FileInfo::new(runtime.dir_context(), full_path, true);
	let file_info = file_info.into_lua(lua)?;

	Ok(file_info)
}

/// ## Lua Documentation
///
/// Moves a file from `src_path` to `dest_path`, returning a [`FileInfo`] object for the destination.
///
/// ```lua
/// -- API Signature
/// aip.file.move(src_path: string, dest_path: string, options?: {overwrite?: boolean}): FileInfo
/// ```
///
/// Renames (moves) the file at `src_path` to `dest_path`.
/// Both paths are resolved relative to the workspace root and support pack references (`ns@pack/...`).
/// Parent directories for the destination are created automatically if they don't exist.
///
/// ### Arguments
///
/// - `src_path: string` - The source file path.
/// - `dest_path: string` - The destination file path.
/// - `options?: table` (optional) - Options:
///   - `overwrite?: boolean`: If `false`, the operation fails if the destination exists. Defaults to `false`.
///
/// ### Returns
///
/// - `FileInfo`: A [`FileInfo`] object for the moved destination file.
///
/// ### Error
///
/// Returns an error if the source file doesn't exist, if the source or destination is outside the workspace
/// (or restricted areas), or if an I/O error occurs (e.g., cross-device move failure).
pub(super) fn file_move(
	lua: &Lua,
	runtime: &Runtime,
	src_path: String,
	dest_path: String,
	options: Option<FileOverOptions>,
) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let options = options.unwrap_or_default();

	let src_full = dir_context.resolve_path(runtime.session(), (&src_path).into(), PathResolver::WksDir, None)?;
	let dest_full = dir_context.resolve_path(runtime.session(), (&dest_path).into(), PathResolver::WksDir, None)?;

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.move requires a aipack workspace setup")?;

	check_access_delete(&src_full, wks_dir)?;
	check_access_write(&dest_full, wks_dir)?;

	if !src_full.exists() {
		return Err(Error::custom(format!("Move file failed - Source `{src_path}` does not exist")).into());
	}

	if !options.overwrite() && dest_full.exists() {
		return Err(Error::custom(format!(
			"Move file failed - Destination `{dest_path}` already exists and overwrite is set to false.\nUse `aip.file.move(src_path, dst_path,{{overwrite = true}}` to allow overwrite."
		))
		.into());
	}

	ensure_file_dir(&dest_full).map_err(Error::from)?;

	std::fs::rename(&src_full, &dest_full)
		.map_err(|err| Error::custom(format!("Fail to move from `{src_path}` to `{dest_path}`.\nCause {err}")))?;

	let rel_dest = dest_full.diff(wks_dir).unwrap_or_else(|| dest_full.clone());
	get_hub().publish_sync(format!("-> Lua aip.file.move called to: {rel_dest}"));

	let file_info = FileInfo::new(runtime.dir_context(), dest_full, true);
	let file_info = file_info.into_lua(lua)?;

	Ok(file_info)
}

/// ## Lua Documentation
///
/// Copies a file from `src_path` to `dest_path`, returning a [`FileInfo`] object for the destination.
///
/// ```lua
/// -- API Signature
/// aip.file.copy(src_path: string, dest_path: string, options?: {overwrite?: boolean}): FileInfo
/// ```
///
/// Performs a binary, streaming copy of the file at `src_path` to `dest_path`.
/// Both paths are resolved relative to the workspace root and support pack references (`ns@pack/...`).
/// Parent directories for the destination are created automatically if they don't exist.
///
/// ### Arguments
///
/// - `src_path: string` - The source file path.
/// - `dest_path: string` - The destination file path.
/// - `options?: table` (optional) - Options:
///   - `overwrite?: boolean`: If `false`, the operation fails if the destination exists. Defaults to `false`.
///
/// ### Returns
///
/// - `FileInfo`: A [`FileInfo`] object for the copied destination file.
///
/// ### Error
///
/// Returns an error if the source file doesn't exist, if the destination is outside the workspace,
/// or if an I/O error occurs.
pub(super) fn file_copy(
	lua: &Lua,
	runtime: &Runtime,
	src_path: String,
	dest_path: String,
	options: Option<FileOverOptions>,
) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let options = options.unwrap_or_default();

	let src_full = dir_context.resolve_path(runtime.session(), (&src_path).into(), PathResolver::WksDir, None)?;
	let dest_full = dir_context.resolve_path(runtime.session(), (&dest_path).into(), PathResolver::WksDir, None)?;

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.copy requires a aipack workspace setup")?;

	check_access_write(&dest_full, wks_dir)?;

	if !options.overwrite() && dest_full.exists() {
		return Err(Error::custom(format!(
			"Copy file failed - Destination `{dest_path}` already exists and overwrite is set to false.\nUse `aip.file.copy(src_path, dst_path,{{overwrite = true}}` to allow overwrite."
		))
		.into());
	}

	ensure_file_dir(&dest_full).map_err(Error::from)?;

	let mut src_file = File::open(&src_full)
		.map_err(|err| Error::custom(format!("Fail to open source file `{src_path}` for copy.\nCause {err}")))?;

	let mut dest_file = File::create(&dest_full).map_err(|err| {
		Error::custom(format!(
			"Fail to create destination file `{dest_path}` for copy.\nCause {err}"
		))
	})?;

	std::io::copy(&mut src_file, &mut dest_file)
		.map_err(|err| Error::custom(format!("Fail to copy from `{src_path}` to `{dest_path}`.\nCause {err}")))?;

	let rel_dest = dest_full.diff(wks_dir).unwrap_or_else(|| dest_full.clone());
	get_hub().publish_sync(format!("-> Lua aip.file.copy called to: {rel_dest}"));

	let file_info = FileInfo::new(runtime.dir_context(), dest_full, true);
	let file_info = file_info.into_lua(lua)?;

	Ok(file_info)
}

/// ## Lua Documentation
///
/// Deletes a file, returning a boolean indicating success.
///
/// ```lua
/// -- API Signature
/// aip.file.delete(path: string): boolean
/// ```
///
/// Attempts to delete the file specified by `path`.
/// The path is resolved relative to the workspace root. If the file does not exist, returns `false`.
///
/// Security:
/// - Deleting files is only allowed within the current workspace directory.
/// - Deleting files under the shared base directory (`~/.aipack-base/`) is not allowed.
///
/// ### Arguments
///
/// - `path: string` - The path to the file to delete, relative to the workspace root.
///
/// ### Returns
///
/// - `boolean`: `true` if a file was deleted, `false` if the file did not exist.
///
/// ### Error
///
/// Returns an error if:
/// - The path attempts to delete outside the allowed workspace directory.
/// - The target is in the `.aipack-base` folder (always forbidden).
/// - The file cannot be deleted due to permissions or other I/O errors.
/// - The operation requires a workspace context, but none is found.
pub(super) fn file_delete(lua: &Lua, runtime: &Runtime, rel_path: String) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let full_path = dir_context.resolve_path(runtime.session(), (&rel_path).into(), PathResolver::WksDir, None)?;

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.delete requires a aipack workspace setup")?;

	check_access_delete(&full_path, wks_dir)?;

	let removed = if full_path.exists() {
		// std::fs::remove_file(&full_path).map(|_| true).map_err(Error::from)?
		safer_trash_file(&full_path, None)?
	} else {
		false
	};

	if removed {
		let rel_path = full_path.diff(wks_dir).unwrap_or_else(|| full_path.clone());
		get_hub().publish_sync(format!("-> Lua aip.file.delete called on: {rel_path}"));
	}

	removed.into_lua(lua)
}

/// ## Lua Documentation
///
/// Appends string content to a file, returning an updated [`FileInfo`] object.
///
/// ```lua
/// -- API Signature
/// aip.file.append(rel_path: string, content: string): FileInfo
/// ```
///
/// Appends the provided `content` string to the end of the file specified by `rel_path`.
/// The path is resolved relative to the workspace root. If the file does not exist, it will be created.
/// If the directory structure does not exist, it will be created.
///
/// ### Arguments
///
/// - `rel_path: string` - The path to the file where the content should be appended, relative to the workspace root.
/// - `content: string`  - The string content to append to the file.
///
/// ### Returns
///
/// - `FileInfo`: The updated [`FileInfo`] for the file.
///
/// ### Example
///
/// ```lua
/// -- Append a log entry to a log file
/// aip.file.append("logs/app.log", "INFO: User logged in.\n")
///
/// -- Create a file and append if it doesn't exist
/// aip.file.append("notes.txt", "- Remember to buy milk.\n")
/// aip.file.append("notes.txt", "- Finish report.\n")
/// ```
///
/// ### Error
///
/// Returns an error if:
/// - The directory structure cannot be created.
/// - The file cannot be opened for appending (e.g., due to permissions).
/// - An I/O error occurs during writing.
///
/// ```ts
/// {
///   error: string // Error message (e.g., permission denied, I/O error)
/// }
/// ```
pub(super) fn file_append(
	lua: &Lua,
	runtime: &Runtime,
	rel_path: String,
	content: String,
) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let full_path = dir_context.resolve_path(runtime.session(), (&rel_path).into(), PathResolver::WksDir, None)?;
	let lock_handle = runtime.file_write_manager().lock_for_path(&full_path);
	let _guard = lock_handle.lock();

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.append requires a aipack workspace setup")?;

	check_access_write(&full_path, wks_dir)?;

	ensure_file_dir(&full_path).map_err(Error::from)?;

	let mut file = std::fs::OpenOptions::new()
		.append(true)
		.create(true)
		.open(&full_path)
		.map_err(Error::from)?;

	file.write_all(content.as_bytes())?;

	// NOTE: Could be too many prints
	// get_hub().publish_sync(format!("-> Lua aip.file.append called on: {}", rel_path));

	let file_info = FileInfo::new(runtime.dir_context(), full_path, true);
	let file_info = file_info.into_lua(lua)?;

	Ok(file_info)
}

/// ## Lua Documentation
///
/// Ensures a file exists, returning its [`FileInfo`].
///
/// If the file does not exist, it's created with optional content.
/// If it exists and is empty, it can be optionally overwritten.
///
/// ```lua
/// -- API Signature
/// aip.file.ensure_exists(path: string, content?: string, options?: {content_when_empty?: boolean}): FileInfo
/// ```
///
/// Checks if the file at `path` (relative to the workspace root) exists.
/// - If the file does not exist:
///   - Creates the necessary directory structure.
///   - Creates the file.
///   - Writes the `content` (or an empty string if `content` is nil) to the new file.
/// - If the file exists:
///   - Checks if `options.content_when_empty` is true.
///   - If true, checks if the file is empty (contains only whitespace or is zero-length).
///   - If the file is empty and `content_when_empty` is true, overwrites the file with `content` (or an empty string if `content` is nil).
///
/// This function is intended for files, not directories.
///
/// ### Arguments
///
/// - `path: string` - The path to the file, relative to the workspace root.
/// - `content?: string` (optional) - The content to write to the file if it's created or if it's empty and `content_when_empty` is true. Defaults to an empty string if nil.
/// - `options?: table` (optional) - A table containing options:
///   - `content_when_empty?: boolean` (optional): If true, the `content` will be written to the file if the file is empty (or only contains whitespace). Defaults to `false`.
///
/// ### Returns
///
/// - `FileInfo`: The [`FileInfo`] for the file.
///
/// ### Example
///
/// ```lua
/// -- Ensure a config file exists, creating it with defaults if needed
/// local config_content = "-- Default Settings --\nenabled=true"
/// local file_info = aip.file.ensure_exists("config/settings.lua", config_content)
/// print("Ensured file:", file_info.path)
///
/// -- Ensure a log file exists, but don't overwrite if it has content
/// aip.file.ensure_exists("logs/activity.log")
///
/// -- Ensure a placeholder file exists, writing content only if it's empty
/// local placeholder = "-- TODO: Add content --"
/// aip.file.ensure_exists("src/module.lua", placeholder, {content_when_empty = true})
/// ```
///
/// ### Error
///
/// Returns an error if:
/// - The directory structure cannot be created.
/// - The file cannot be created or written to (e.g., due to permissions).
/// - Metadata cannot be retrieved for the file.
///
/// ```ts
/// {
///   error: string // Error message
/// }
/// ```
pub(super) fn file_ensure_exists(
	lua: &Lua,
	runtime: &Runtime,
	path: String,
	content: Option<String>,
	options: Option<EnsureExistsOptions>,
) -> mlua::Result<mlua::Value> {
	let options = options.unwrap_or_default();

	let rel_path = simple_fs::SPath::new(path);
	let full_path =
		runtime
			.dir_context()
			.resolve_path(runtime.session(), rel_path.clone(), PathResolver::WksDir, None)?;

	let lock_handle = runtime.file_write_manager().lock_for_path(&full_path);
	let _guard = lock_handle.lock();

	let dir_context = runtime.dir_context();
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.ensure_exists requires a aipack workspace setup")?;
	check_access_write(&full_path, wks_dir)?;

	// if the file does not exist, create it.
	if !full_path.exists() {
		simple_fs::ensure_file_dir(&full_path).map_err(|err| Error::custom(err.to_string()))?;
		let content = content.unwrap_or_default();
		write(&full_path, content)?;
	}
	// if we have the options.content_when_empty flag, if empty
	else if options.content_when_empty && crate::support::files::is_file_empty(&full_path)? {
		let content = content.unwrap_or_default();
		write(&full_path, content)?;
	}

	let file_info = FileInfo::new(runtime.dir_context(), rel_path, &full_path);

	file_info.into_lua(lua)
}

/// ## Lua Documentation
///
/// Ensures a directory exists, returning whether it was created.
///
/// ```lua
/// -- API Signature
/// aip.file.ensure_dir(path: string): boolean
/// ```
///
/// Checks if the directory at `path` (relative to the workspace root) exists.
/// - If the directory does not exist:
///   - Creates the necessary parent directory structure.
///   - Creates the directory.
/// - If the directory already exists:
///   - Leaves it as-is and returns `false`.
///
/// If the target path exists but is a file, this function returns an error.
///
/// ### Arguments
///
/// - `path: string` - The path to the directory, relative to the workspace root.
///
/// ### Returns
///
/// - `boolean`: `true` if the directory was created, `false` if it already existed.
///
/// ### Example
///
/// ```lua
/// local created = aip.file.ensure_dir("docs/generated")
/// if created then
///   print("Directory created")
/// end
/// ```
///
/// ### Error
///
/// Returns an error if:
/// - The path attempts to write outside the allowed workspace or base directories.
/// - The target path exists but is not a directory.
/// - The directory cannot be created due to permissions or other I/O errors.
pub(super) fn file_ensure_dir(lua: &Lua, runtime: &Runtime, path: String) -> mlua::Result<mlua::Value> {
	let dir_context = runtime.dir_context();
	let full_path = process_path_reference(runtime, &path)?;
	let lock_handle = runtime.file_write_manager().lock_for_path(&full_path);
	let _guard = lock_handle.lock();

	// We might not want that once workspace is truely optional
	let wks_dir = dir_context.try_wks_dir_with_err_ctx("aip.file.ensure_dir requires a aipack workspace setup")?;

	check_access_write(&full_path, wks_dir)?;

	if full_path.exists() {
		if !full_path.is_dir() {
			return Err(Error::custom(format!(
				"Ensure dir failed - Path `{path}` already exists and is not a directory"
			))
			.into());
		}

		return false.into_lua(lua);
	}

	std::fs::create_dir_all(&full_path)
		.map_err(|err| Error::custom(format!("Fail to ensure dir `{path}`.\nCause {err}")))?;

	true.into_lua(lua)
}

// region:    --- Options
#[derive(Debug, Default)]
pub struct EnsureExistsOptions {
	/// Set the eventual provided content if the file is empty (only whitespaces)
	pub content_when_empty: bool,
}

impl FromLua for EnsureExistsOptions {
	fn from_lua(value: Value, _lua: &Lua) -> mlua::Result<Self> {
		let table = value
			.as_table()
			.ok_or(crate::Error::custom("EnsureExistsOptions should be a table"))?;
		let set_content_when_empty = table.get("content_when_empty")?;
		Ok(Self {
			content_when_empty: set_content_when_empty,
		})
	}
}

// endregion: --- Options

// region:    --- Tests

#[cfg(test)]
mod tests {
	type Result<T> = core::result::Result<T, Box<dyn std::error::Error>>; // For tests.

	use crate::_test_support::{
		assert_contains, clean_sanbox_01_tmp_file, gen_sandbox_01_temp_file_path, gen_tmp_test_path,
		resolve_sandbox_01_path, run_reflective_agent, run_reflective_agent_with_runtime, save_file_content,
	};
	use crate::runtime::Runtime;

	/// Note: need the multi-thread, because save do a `get_hub().publish_sync`
	///       which does a tokio blocking (requiring multi thread)
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_simple_ok() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_simple_ok.md");
		let fx_content = "hello from test_file_save_simple_ok";

		// -- Exec
		let _res = run_reflective_agent(
			&format!(r#"return aip.file.save("{fx_dest_path}", "{fx_content}");"#),
			None,
		)
		.await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_ok_in_base() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.aipack_paths()
			.aipack_base_dir()
			.join(".tmp/test_lua_file_save_ok_in_base.md");
		let fx_content = "hello from test_lua_file_save_ok_in_base";

		// -- Exec
		let _res = run_reflective_agent(
			&format!(r#"return aip.file.save("{fx_dest_path}", "{fx_content}");"#),
			None,
		)
		.await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content);

		Ok(())
	}

	/// Note: need the multi-thread, because save do a `get_hub().publish_sync`
	///       which does a tokio blocking (requiring multi thread)
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_err_out_workspace() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join("../.tmp/test_lua_file_save_err_out_workspace.md");
		let fx_content = "hello from test_lua_file_save_err_out_workspace";

		// -- Exec
		let res = run_reflective_agent(
			&format!(r#"return aip.file.save("{fx_dest_path}", "{fx_content}");"#),
			None,
		)
		.await;

		// -- Check
		let Err(err) = res else { panic!("Should return error") };
		assert!(err.to_string().contains("does not belong to the workspace dir"));

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_with_trim_start() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_with_trim_start.md");
		let fx_content_in = "   Leading spaces and content.\\n";
		let fx_content_expected = "Leading spaces and content.\n";
		let fx_options = "{trim_start = true}";

		// -- Exec
		let lua_code = format!(
			r#"return aip.file.save("{}", "{}", {});"#,
			fx_dest_path, fx_content_in, fx_options
		);
		let _res = run_reflective_agent(&lua_code, None).await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content_expected);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_with_trim_end() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_with_trim_end.md");
		// Note: trailing spaces, tab, and newlines will be removed.
		let fx_content_in = "Content and trailing spaces.   \\n\\t";
		let fx_content_expected = "Content and trailing spaces.";
		let fx_options = "{trim_end = true}";

		// -- Exec
		let lua_code = format!(
			r#"return aip.file.save("{}", "{}", {});"#,
			fx_dest_path, fx_content_in, fx_options
		);
		let _res = run_reflective_agent(&lua_code, None).await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content_expected);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_with_single_trailing_newline_add() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_with_single_trailing_newline_add.md");
		let fx_content_in = "Content without newline";
		let fx_content_expected = "Content without newline\n";
		let fx_options = "{single_trailing_newline = true}";

		// -- Exec
		let lua_code = format!(
			r#"return aip.file.save("{}", "{}", {});"#,
			fx_dest_path, fx_content_in, fx_options
		);
		let _res = run_reflective_agent(&lua_code, None).await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content_expected);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_with_single_trailing_newline_remove_extra() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_with_single_trailing_newline_remove_extra.md");
		let fx_content_in = "Content with multiple newlines\\n\\n\\n"; // 3 newlines
		let fx_content_expected = "Content with multiple newlines\n"; // 1 newline
		let fx_options = "{single_trailing_newline = true}";

		// -- Exec
		let lua_code = format!(
			r#"return aip.file.save("{}", "{}", {});"#,
			fx_dest_path, fx_content_in, fx_options
		);
		let _res = run_reflective_agent(&lua_code, None).await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content_expected);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_save_with_combo_options() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dest_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_save_with_combo_options.md");

		// Content: leading space, trailing space, multiple trailing newlines
		let fx_content_in = "   Content with all trims and newlines.  \\n\\n";

		// Expected result after trim_start, trim_end, then single_trailing_newline
		let fx_content_expected = "Content with all trims and newlines.\n";
		let fx_options = "{trim_start = true, trim_end = true, single_trailing_newline = true}";

		// -- Exec
		let lua_code = format!(
			r#"return aip.file.save("{}", "{}", {});"#,
			fx_dest_path, fx_content_in, fx_options
		);
		let _res = run_reflective_agent(&lua_code, None).await?;

		// -- Check
		let file_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(file_content, fx_content_expected);

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_simple_ok() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let wks_dir = dir_context.wks_dir().ok_or("Should have workspace setup")?;

		let fx_src_path = "agent-script/agent-hello.aip";
		let fx_src_full_path = wks_dir.join(fx_src_path);

		let fx_dest_rel = gen_sandbox_01_temp_file_path("copy_dest.aip");
		let fx_dest_path = wks_dir.join(&fx_dest_rel);

		// -- Exec
		let _res = run_reflective_agent_with_runtime(
			&format!(r#"return aip.file.copy("{fx_src_path}", "{fx_dest_path}");"#),
			None,
			runtime,
		)
		.await?;

		// -- Check
		assert!(fx_dest_path.exists());
		let src_content = std::fs::read_to_string(fx_src_full_path)?;
		let dest_content = std::fs::read_to_string(fx_dest_path)?;
		assert_eq!(src_content, dest_content);

		// -- Clean
		clean_sanbox_01_tmp_file(fx_dest_rel)?;

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_simple_ok() -> Result<()> {
		// -- Setup & Fixtures
		let fx_src = gen_sandbox_01_temp_file_path("move_src.txt");
		let fx_dest = gen_sandbox_01_temp_file_path("move_dest.txt");
		let fx_content = "move content";

		// -- Exec
		let res = run_reflective_agent(
			&format!(
				r#"
                aip.file.save("{fx_src}", "{fx_content}")
                local info = aip.file.move("{fx_src}", "{fx_dest}")
                return {{
                    exists_src = aip.file.exists("{fx_src}"),
                    exists_dest = aip.file.exists("{fx_dest}"),
                    dest_path = info.path
                }}
            "#
			),
			None,
		)
		.await?;

		// -- Check
		assert!(!res.x_get_bool("exists_src")?);
		assert!(res.x_get_bool("exists_dest")?);
		assert_contains(res.x_get_str("dest_path")?, fx_dest.as_str());

		let fx_src_full = resolve_sandbox_01_path(&fx_src);
		let fx_dest_full = resolve_sandbox_01_path(&fx_dest);

		assert!(!fx_src_full.exists());
		assert_eq!(std::fs::read_to_string(fx_dest_full)?, fx_content);

		// -- Clean
		clean_sanbox_01_tmp_file(fx_dest)?;

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_from_outside_workspace_ok() -> Result<()> {
		check_file_transfer(FCopy, OutsideWorkspaceAbsolute, WorkspaceRelative, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_from_outside_workspace_denied() -> Result<()> {
		check_file_transfer(
			FMove,
			OutsideWorkspaceAbsolute,
			WorkspaceRelative,
			Some("Delete file protection"),
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_to_outside_workspace_denied() -> Result<()> {
		check_file_transfer(
			FCopy,
			WorkspaceRelative,
			OutsideWorkspaceRelative,
			Some("Save file protection"),
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_to_outside_workspace_denied() -> Result<()> {
		check_file_transfer(
			FMove,
			WorkspaceRelative,
			OutsideWorkspaceRelative,
			Some("Save file protection"),
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_tmp_ok() -> Result<()> {
		check_file_transfer(FCopy, SessionTmpReference, SessionTmpReference, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_tmp_ok() -> Result<()> {
		check_file_transfer(FMove, SessionTmpReference, SessionTmpReference, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_tilde_ok() -> Result<()> {
		check_file_transfer(FCopy, WorkspaceTilde, WorkspaceTilde, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_tilde_ok() -> Result<()> {
		check_file_transfer(FMove, WorkspaceTilde, WorkspaceTilde, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_pack_workspace_ok() -> Result<()> {
		check_file_transfer(
			FCopy,
			WorkspacePackSupportReference,
			WorkspacePackSupportReference,
			None,
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_pack_workspace_ok() -> Result<()> {
		check_file_transfer(
			FMove,
			WorkspacePackSupportReference,
			WorkspacePackSupportReference,
			None,
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_to_pack_base_ok() -> Result<()> {
		check_file_transfer(FCopy, WorkspaceRelative, BasePackSupportReference, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_from_pack_base_ok() -> Result<()> {
		check_file_transfer(FCopy, BasePackSupportReference, WorkspaceRelative, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_to_pack_base_ok() -> Result<()> {
		check_file_transfer(FMove, WorkspaceRelative, BasePackSupportReference, None).await
	}

	/// Interesting case. Copy to/from Base/Workspace should be fine, but only Move to Base should be allowed.
	/// Move FROM Base should be denined
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_from_pack_base_denied() -> Result<()> {
		check_file_transfer(
			FMove,
			BasePackSupportReference,
			WorkspaceRelative,
			Some("Delete file protection"),
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_from_pack_custom_ok() -> Result<()> {
		check_file_transfer(FCopy, BaseCustomPackReference, WorkspaceRelative, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_copy_to_pack_custom_ok() -> Result<()> {
		check_file_transfer(FCopy, WorkspaceRelative, BaseCustomPackReference, None).await
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_to_pack_custom_ok() -> Result<()> {
		check_file_transfer(FMove, WorkspaceRelative, BaseCustomPackReference, None).await
	}

	/// Interesting case. Copy to/from Base/Workspace should be fine, but only Move to Base should be allowed.
	/// Move FROM Base should be denined
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_move_from_pack_custom_denied() -> Result<()> {
		check_file_transfer(
			FMove,
			BaseCustomPackReference,
			WorkspaceRelative,
			Some("Delete file protection"),
		)
		.await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn test_lua_file_tmp_with_ctx() -> Result<()> {
		// -- Setup & Fixtures
		let fx_content = "Hello tmp content";
		let fx_path = "my-dir/some-tmp-file.aip";
		let fx_code = format!(
			r#"
local path = CTX.TMP_DIR .. "/{fx_path}"
aip.file.save(path,"{fx_content}")
return {{
   file    = aip.file.load(path),
	 session = CTX.SESSION_UID
}}
		"#
		);

		// -- Exec
		let res = run_reflective_agent(&fx_code, None).await?;

		// -- Check
		let content = res.x_get_str("/file/content")?;
		let path = res.x_get_str("/file/path")?;
		let session = res.x_get_str("session")?;

		assert_eq!(content, fx_content);
		assert_ends_with(path, &format!(".aipack/.session/{session}/tmp/{fx_path}"));

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn test_lua_file_tmp_with_var() -> Result<()> {
		// -- Setup & Fixtures
		let fx_content = "Hello tmp content";
		let fx_path = "my-dir/tmp_with_var_file.txt";
		let fx_tmp_path = format!("$tmp/{fx_path}");
		let fx_code = format!(
			r#"
	local path = "{fx_tmp_path}"
	aip.file.save(path,"{fx_content}")
	local files = aip.file.list_load("$tmp/**/*.*")
	return {{
	   file    = aip.file.load(path),
		 files   = files,
		 session = CTX.SESSION_UID
	}}
			"#
		);

		// -- Exec
		let res = run_reflective_agent(&fx_code, None).await?;

		// -- Check
		let content = res.x_get_str("/file/content")?;
		let path = res.x_get_str("/file/path")?;
		let file_name = res.x_get_str("/file/name")?;
		// let session = res.x_get_str("session")?;

		assert_eq!(content, fx_content);
		assert_eq!(file_name, "tmp_with_var_file.txt");
		assert_ends_with(path, &fx_tmp_path);
		// assert_ends_with(path, &format!("$tmp/{fx_path}"));

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_ensure_dir_create_ok() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();

		let fx_dir_rel = gen_sandbox_01_temp_file_path("ensure_dir");
		let fx_dir_root = dir_context.wks_dir().ok_or("Should have workspace setup")?.join(&fx_dir_rel);

		let fx_dir_path = fx_dir_root.join("nested/dir");

		assert!(!fx_dir_root.exists());

		// -- Exec
		let lua_code = format!(r#"return aip.file.ensure_dir("{fx_dir_path}");"#);
		let res = run_reflective_agent_with_runtime(&lua_code, None, runtime).await?;

		// -- Check
		assert!(res.as_bool().ok_or("Should return bool")?);
		assert!(fx_dir_path.exists());
		assert!(fx_dir_path.is_dir());

		// -- Clean
		std::fs::remove_dir_all(&fx_dir_root)?;

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_ensure_dir_existing_dir_returns_false() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_dir_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_ensure_dir_existing_dir_returns_false");
		std::fs::create_dir_all(&fx_dir_path)?;

		// -- Exec
		let res = run_reflective_agent(&format!(r#"return aip.file.ensure_dir("{fx_dir_path}");"#), None).await?;

		// -- Check
		assert!(!res.as_bool().ok_or("Should return bool")?);
		assert!(fx_dir_path.exists());
		assert!(fx_dir_path.is_dir());

		Ok(())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn test_lua_file_ensure_dir_err_when_file_exists() -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let dir_context = runtime.dir_context();
		let fx_file_path = dir_context
			.wks_dir()
			.ok_or("Should have workspace setup")?
			.join(".tmp/test_lua_file_ensure_dir_err_when_file_exists.txt");
		std::fs::write(&fx_file_path, "some content")?;

		// -- Exec
		let res = run_reflective_agent(&format!(r#"return aip.file.ensure_dir("{fx_file_path}");"#), None).await;

		// -- Check
		let Err(err) = res else { panic!("Should return error") };
		assert_contains(&err.to_string(), "already exists and is not a directory");

		Ok(())
	}

	// region:    --- Support for Tests

	use crate::_test_support::assert_ends_with;
	use FileTransferOperation::{FCopy, FMove};
	use FileTransferPathKind::*;
	use simple_fs::SPath;
	use value_ext::JsonValueExt as _;

	#[derive(Clone, Copy, Debug)]
	enum FileTransferOperation {
		FCopy,
		FMove,
	}

	#[derive(Clone, Copy, Debug)]
	enum FileTransferPathKind {
		/// Workspace-relative path, e.g. `.tmp/file.txt`.
		WorkspaceRelative,
		/// Home-relative path pointing inside the workspace, e.g. `~/project/.tmp/file.txt`.
		WorkspaceTilde,
		/// Session-relative temporary path, e.g. `$tmp/file.txt`.
		SessionTmpReference,
		/// Absolute path pointing outside the workspace, e.g. `/home/user/other/file.txt`.
		OutsideWorkspaceAbsolute,
		/// Workspace-relative path escaping the workspace, e.g. `../.tmp/file.txt`.
		OutsideWorkspaceRelative,
		/// Pack workspace support path, e.g. `ns_a@pack_a_1$workspace/file.txt`.
		/// Resolves inside `.aipack/support/pack/ns_a/pack_a_1/`.
		WorkspacePackSupportReference,
		/// Pack base support path, e.g. `ns_b@pack_b_2$base/file.txt`.
		/// Resolves inside `.aipack-base/support/pack/ns_b/pack_b_2/`.
		BasePackSupportReference,
		/// Ordinary pack reference, e.g. `ns_b@pack_b_2/file.txt`.
		/// Resolves inside `.aipack-base/pack/custom/ns_b/pack_b_2/`.
		BaseCustomPackReference,
	}

	/// A path supplied to the Lua API and its independently determined
	/// expected location on the filesystem.
	struct FileTransferPathFixture {
		lua_path: String,
		expected_fs_path: SPath,
	}

	fn build_file_transfer_path_fixture(
		runtime: &Runtime,
		path_kind: FileTransferPathKind,
		file_name: &str,
	) -> Result<FileTransferPathFixture> {
		use FileTransferPathKind::*;

		let dir_context = runtime.dir_context();
		let workspace_dir = dir_context.wks_dir().ok_or("Should have workspace setup")?;

		// -- Determine expected filesystem location
		let expected_fs_path = match path_kind {
			WorkspaceRelative | WorkspaceTilde => workspace_dir.join(".tmp").join(file_name),

			SessionTmpReference => dir_context
				.aipack_paths()
				.tmp_dir(runtime.session())
				.ok_or("Should have session tmp directory")?
				.join(file_name),

			OutsideWorkspaceAbsolute | OutsideWorkspaceRelative => {
				SPath::new(".").canonicalize()?.join(gen_tmp_test_path(file_name))
			}

			WorkspacePackSupportReference => workspace_dir.join(".aipack/support/pack/ns_a/pack_a_1").join(file_name),

			BasePackSupportReference => dir_context
				.aipack_paths()
				.aipack_base_dir()
				.join("support/pack/ns_b/pack_b_2")
				.join(file_name),

			BaseCustomPackReference => dir_context
				.aipack_paths()
				.aipack_base_dir()
				.join("pack/custom/ns_b/pack_b_2")
				.join(file_name),
		};

		// -- Construct path supplied to Lua
		let lua_path = match path_kind {
			WorkspaceRelative | OutsideWorkspaceRelative => expected_fs_path
				.diff(workspace_dir)
				.ok_or("Cannot express fixture relative to workspace")?
				.to_string(),

			WorkspaceTilde => {
				let relative_to_home = expected_fs_path
					.diff(dir_context.home_dir())
					.ok_or("Cannot express fixture relative to home directory")?;

				format!("~/{relative_to_home}")
			}

			SessionTmpReference => {
				format!("$tmp/{file_name}")
			}

			OutsideWorkspaceAbsolute => expected_fs_path.to_string(),

			WorkspacePackSupportReference => {
				format!("ns_a@pack_a_1$workspace/{file_name}")
			}

			BasePackSupportReference => {
				format!("ns_b@pack_b_2$base/{file_name}")
			}

			BaseCustomPackReference => format!("ns_b@pack_b_2/{file_name}"),
		};

		Ok(FileTransferPathFixture {
			lua_path,
			expected_fs_path,
		})
	}

	/// Verify a file transfer between independently constructed path fixtures.
	///
	/// Both fixtures initially refer to nonexistent files.
	/// Source is populated before execution.
	///
	/// A successful copy:
	/// - preserves the source
	/// - creates the destination
	///
	/// A successful move
	/// - removes the source
	/// - creates the destination
	///
	/// Rejected transfer:
	/// - preserves the source
	/// - does not create the destination
	async fn check_file_transfer(
		operation: FileTransferOperation,
		src_path_kind: FileTransferPathKind,
		dest_path_kind: FileTransferPathKind,
		expected_error: Option<&str>,
	) -> Result<()> {
		// -- Setup & Fixtures
		let runtime = Runtime::new_test_runtime_sandbox_01().await?;
		let fx_content = "transfer content";
		let fx_id = uuid::Uuid::now_v7();

		let source_file_name = format!("{fx_id}-src.txt");
		let fx_src = build_file_transfer_path_fixture(&runtime, src_path_kind, &source_file_name)?;

		let dest_file_name = format!("{fx_id}-dest.txt");
		let fx_dest = build_file_transfer_path_fixture(&runtime, dest_path_kind, &dest_file_name)?;

		assert!(!fx_src.expected_fs_path.exists());
		assert!(!fx_dest.expected_fs_path.exists());

		save_file_content(&fx_src.expected_fs_path, fx_content)?;

		// -- Exec
		let operation_name = match operation {
			FileTransferOperation::FCopy => "copy",
			FileTransferOperation::FMove => "move",
		};

		let lua_code = format!(
			r#"return aip.file.{operation_name}("{}", "{}")"#,
			fx_src.lua_path, fx_dest.lua_path
		);

		let res = run_reflective_agent_with_runtime(&lua_code, None, runtime).await;

		// -- Check destination
		match expected_error {
			Some(expected) => {
				let Err(err) = res else {
					panic!("Expected transfer to fail: {lua_code}");
				};

				assert_contains(&err.to_string(), expected);
				// Error means we should not have created destination file
				assert!(!fx_dest.expected_fs_path.exists());
			}
			None => {
				res?;
				assert_eq!(std::fs::read_to_string(&fx_dest.expected_fs_path)?, fx_content,);
			}
		}

		// -- Check source
		let source_should_remain_in_place =
			matches!(operation, FileTransferOperation::FCopy) || expected_error.is_some();

		assert_eq!(fx_src.expected_fs_path.exists(), source_should_remain_in_place);

		if source_should_remain_in_place {
			assert_eq!(std::fs::read_to_string(&fx_src.expected_fs_path)?, fx_content,);
		}

		// -- Clean
		if source_should_remain_in_place {
			std::fs::remove_file(&fx_src.expected_fs_path)?;
		}

		if expected_error.is_none() {
			std::fs::remove_file(&fx_dest.expected_fs_path)?;
		}

		Ok(())
	}

	// endregion: --- Support for Tests
}

// endregion: --- Tests
