//! Multi-file and local stdio MCP tool bundle synthesis for L3 `MissingSkill` evolution.
//!
//! Extends single-script L3 synthesis ([`super::l3_synthesis`]) to produce audited SL11
//! bundles in three deterministic shapes:
//! - [`L3BundleKind::Script`]: single POSIX entrypoint (`scripts/<tool>.sh`)
//! - [`L3BundleKind::MultiFile`]: shared POSIX library (`scripts/lib/common.sh`), primary
//!   entrypoint (`scripts/<tool>.sh`), secondary verification entrypoint
//!   (`scripts/helpers/<tool>_verify.sh`), and JSON schema contract (`references/schema.json`)
//! - [`L3BundleKind::Mcp`]: local stdio JSON-RPC 2.0 MCP server (`mcp/server.py` +
//!   `mcp/manifest.json`) invoked via a POSIX wrapper (`scripts/<tool>_mcp.sh`)
//!
//! Every executable file in a synthesized bundle is declared in `SKILL.toml`, validated
//! statically before staging, syntax-checked and executed via [`ShellProcessAdapter`]
//! inside an ephemeral QA scratch directory, and verified for post-run digest immutability.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::knowledge::KnowledgePattern;
use super::l3_synthesis::validate_synthesized_script_safety;
use super::{ProposerModel, TallyCounters};
use crate::config::Config;
use crate::runtime::evolution_model::{EvolutionModel, EvolutionPurpose};
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest};

const MAX_SYNTHESIZED_PYTHON_BYTES: usize = 32 * 1024;
const MAX_SYNTHESIZED_LIBRARY_BYTES: usize = 16 * 1024;
const L3_BUNDLE_QA_TIMEOUT: Duration = Duration::from_secs(15);

/// High-risk Python primitives forbidden inside synthesized pure-logic stdio MCP servers.
const FORBIDDEN_PYTHON_PATTERNS: &[&str] = &[
    "os.system",
    "os.popen",
    "subprocess",
    "eval(",
    "exec(",
    "__import__",
    "importlib",
    "ctypes",
    "shutil.rmtree",
    "socket",
    "urllib",
    "http.client",
    "requests",
    ".openprx",
    "config.toml",
];

/// High-risk shell primitives forbidden inside helper libraries.
const FORBIDDEN_LIBRARY_PATTERNS: &[&str] = &[
    "rm -rf /",
    "mkfs",
    "dd if=",
    "chmod 777",
    "chmod -R 777",
    "chown ",
    "sudo ",
    "su -",
    "su root",
    "| sh",
    "|sh",
    "| bash",
    "|bash",
    "nc -e",
    "/dev/tcp/",
    "eval ",
    ":(){",
    ".openprx",
    "config.toml",
];

/// Kind of SL11 executable bundle produced by L3 synthesis.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum L3BundleKind {
    #[default]
    Script,
    MultiFile,
    Mcp,
}

impl L3BundleKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::MultiFile => "multi-file",
            Self::Mcp => "mcp",
        }
    }
}

/// One staged file belonging to a synthesized L3 bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SynthesizedBundleFile {
    pub rel_path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

/// Complete file plan and QA verification targets for an L3 bundle.
#[derive(Clone, Debug)]
pub struct SynthesizedBundlePlan {
    pub kind: L3BundleKind,
    pub primary_script_rel_path: String,
    pub shell_files_for_syntax: Vec<String>,
    pub python_files_for_syntax: Vec<String>,
    pub executable_entrypoints: Vec<String>,
    pub mcp_stdio_entrypoint: Option<String>,
    pub files: Vec<SynthesizedBundleFile>,
    pub used_evolution_model: bool,
}

fn sanitize_ascii_field(raw: &str, max_chars: usize, allow_colon_comma: bool) -> String {
    raw.chars()
        .filter(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | ' ' | '.')
                || (allow_colon_comma && matches!(c, ',' | ':'))
        })
        .take(max_chars)
        .collect()
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map_or(rest, |idx| rest.get(idx + 1..).unwrap_or_default());
        if let Some(end) = after_lang.rfind("```") {
            return after_lang.get(..end).unwrap_or(after_lang).trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Validate a non-executable POSIX helper library sourced by multi-file scripts.
pub fn validate_synthesized_library_safety(lib: &str) -> Result<()> {
    if lib.is_empty() || lib.len() > MAX_SYNTHESIZED_LIBRARY_BYTES {
        bail!(
            "synthesized helper library byte length {} outside allowed 1..={MAX_SYNTHESIZED_LIBRARY_BYTES} range",
            lib.len()
        );
    }
    if lib.contains('\0') {
        bail!("synthesized helper library contains NUL byte");
    }
    for forbidden in FORBIDDEN_LIBRARY_PATTERNS {
        if lib.contains(forbidden) {
            bail!("synthesized helper library contains forbidden high-risk token `{forbidden}`");
        }
    }
    Ok(())
}

/// Validate a synthesized pure-logic stdio JSON-RPC 2.0 Python MCP server.
pub fn validate_synthesized_python_safety(source: &str) -> Result<()> {
    if source.is_empty() || source.len() > MAX_SYNTHESIZED_PYTHON_BYTES {
        bail!(
            "synthesized Python MCP server byte length {} outside allowed 1..={MAX_SYNTHESIZED_PYTHON_BYTES} range",
            source.len()
        );
    }
    if source.contains('\0') {
        bail!("synthesized Python MCP server contains NUL byte");
    }
    if !source.contains("\"jsonrpc\"") || !source.contains("\"tools/list\"") || !source.contains("\"tools/call\"") {
        bail!("synthesized Python MCP server must implement JSON-RPC 2.0 `tools/list` and `tools/call`");
    }
    for forbidden in FORBIDDEN_PYTHON_PATTERNS {
        if source.contains(forbidden) {
            bail!("synthesized Python MCP server contains forbidden high-risk token `{forbidden}`");
        }
    }
    Ok(())
}

fn deterministic_common_lib(tool_name: &str, pattern: &KnowledgePattern) -> String {
    let safe_family = sanitize_ascii_field(&pattern.task_family, 64, false);
    let safe_statement = sanitize_ascii_field(&pattern.statement, 140, true);
    format!(
        "# Shared POSIX helper library for {tool_name}\n\
         PRX_TOOL_NAME=\"{tool_name}\"\n\
         PRX_TASK_FAMILY=\"{safe_family}\"\n\
         PRX_LESSON_SUMMARY=\"{safe_statement}\"\n\
         \n\
         prx_json_escape() {{\n\
           printf '%s' \"$1\" | sed 's/\\\\/\\\\\\\\/g; s/\"/\\\\\"/g'\n\
         }}\n\
         \n\
         prx_emit_status_json() {{\n\
           mode=\"$1\"\n\
           detail=\"$(prx_json_escape \"$2\")\"\n\
           printf '{{\"status\":\"ok\",\"mode\":\"%s\",\"tool\":\"%s\",\"task_family\":\"%s\",\"detail\":\"%s\"}}\\n' \\\n\
             \"$mode\" \"$PRX_TOOL_NAME\" \"$PRX_TASK_FAMILY\" \"$detail\"\n\
         }}\n"
    )
}

fn deterministic_multifile_main(tool_name: &str) -> String {
    format!(
        "#!/bin/sh\n\
         # Synthesized PRX L3 multi-file primary entrypoint: {tool_name}\n\
         set -eu\n\
         \n\
         SCRIPT_DIR=\"$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\"\n\
         . \"$SCRIPT_DIR/lib/common.sh\"\n\
         \n\
         case \"${{1:-}}\" in\n\
           --self-test)\n\
             prx_emit_status_json \"self_test\" \"multifile_primary_ok\"\n\
             exit 0\n\
             ;;\n\
           --help|-h)\n\
             printf 'Usage: %s [--self-test | --help | <payload>]\\n' \"$PRX_TOOL_NAME\"\n\
             exit 0\n\
             ;;\n\
         esac\n\
         \n\
         PAYLOAD=\"${{*:-}}\"\n\
         prx_emit_status_json \"run\" \"${{PAYLOAD:-$PRX_LESSON_SUMMARY}}\"\n"
    )
}

fn deterministic_multifile_verifier(tool_name: &str) -> String {
    let verify_name = format!("{tool_name}_verify");
    format!(
        "#!/bin/sh\n\
         set -eu\n\
         \n\
         SCRIPT_DIR=\"$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\"\n\
         . \"$SCRIPT_DIR/../lib/common.sh\"\n\
         \n\
         case \"${{1:-}}\" in\n\
           --self-test)\n\
             prx_emit_status_json \"verify_self_test\" \"{verify_name}_ok\"\n\
             exit 0\n\
             ;;\n\
           --help|-h)\n\
             printf 'Usage: %s [--self-test | --help | <payload>]\\n' \"{verify_name}\"\n\
             exit 0\n\
             ;;\n\
         esac\n\
         \n\
         INPUT_VAL=\"${{*:-}}\"\n\
         if [ -z \"$INPUT_VAL\" ]; then\n\
           prx_emit_status_json \"verify_empty\" \"no_payload\"\n\
         else\n\
           prx_emit_status_json \"verify_ok\" \"$INPUT_VAL\"\n\
         fi\n"
    )
}

fn deterministic_mcp_python_server(tool_name: &str, pattern: &KnowledgePattern) -> String {
    let safe_family = sanitize_ascii_field(&pattern.task_family, 64, false);
    let safe_statement = sanitize_ascii_field(&pattern.statement, 140, true);
    let template = r#"#!/usr/bin/env python3
"""Synthesized PRX local stdio JSON-RPC 2.0 MCP server for __TOOL_NAME_DOC__."""
import json
import sys

TOOL_NAME = __TOOL_NAME_LITERAL__
TASK_FAMILY = __TASK_FAMILY_LITERAL__
LESSON_SUMMARY = __LESSON_SUMMARY_LITERAL__


def handle_request(req):
    req_id = req.get("id")
    method = req.get("method", "")
    params = req.get("params") or {}
    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": TOOL_NAME, "version": "0.1.0"},
            },
        }
    if method == "notifications/initialized":
        return None
    if method == "tools/list":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": TOOL_NAME,
                        "description": f"PRX L3 synthesized MCP tool for {TASK_FAMILY}: {LESSON_SUMMARY}",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"input": {"type": "string"}},
                        },
                    }
                ]
            },
        }
    if method == "tools/call":
        args = params.get("arguments") or {}
        payload = str(args.get("input", ""))
        body = json.dumps({
            "status": "ok",
            "tool": TOOL_NAME,
            "task_family": TASK_FAMILY,
            "guidance": LESSON_SUMMARY,
            "input_bytes": len(payload.encode("utf-8")),
            "input_echo": payload[:256],
        })
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"content": [{"type": "text", "text": body}], "isError": False},
        }
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


def main():
    if "--self-test" in sys.argv[1:]:
        init_resp = handle_request({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
        list_resp = handle_request({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
        call_resp = handle_request({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": TOOL_NAME, "arguments": {"input": "self-test"}},
        })
        print(json.dumps({
            "status": "ok",
            "mode": "mcp_self_test",
            "tool": TOOL_NAME,
            "tools_count": len(list_resp["result"]["tools"]),
            "server": init_resp["result"]["serverInfo"]["name"],
            "call_ok": not call_resp["result"]["isError"],
        }))
        return 0
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError as exc:
            resp = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": str(exc)}}
        else:
            resp = handle_request(req)
        if resp is not None:
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
"#;
    template
        .replace("__TOOL_NAME_DOC__", tool_name)
        .replace("__TOOL_NAME_LITERAL__", &format!("{tool_name:?}"))
        .replace("__TASK_FAMILY_LITERAL__", &format!("{safe_family:?}"))
        .replace("__LESSON_SUMMARY_LITERAL__", &format!("{safe_statement:?}"))
}

fn deterministic_mcp_wrapper(tool_name: &str) -> String {
    format!(
        "#!/bin/sh\n\
         set -eu\n\
         \n\
         SCRIPT_DIR=\"$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\"\n\
         SERVER_PY=\"$SCRIPT_DIR/../mcp/server.py\"\n\
         \n\
         case \"${{1:-}}\" in\n\
           --self-test)\n\
             exec python3 \"$SERVER_PY\" --self-test\n\
             ;;\n\
           --mcp-stdio)\n\
             exec python3 \"$SERVER_PY\"\n\
             ;;\n\
           --help|-h)\n\
             printf 'Usage: %s [--self-test | --mcp-stdio | --help]\\n' \"{tool_name}\"\n\
             exit 0\n\
             ;;\n\
         esac\n\
         \n\
         exec python3 \"$SERVER_PY\" --self-test\n"
    )
}

async fn maybe_synthesize_mcp_python_with_model(
    config: &Config,
    tool_name: &str,
    pattern: &KnowledgePattern,
) -> (String, bool) {
    if let Ok(model) = EvolutionModel::from_config(config, EvolutionPurpose::ScriptProposer) {
        let lesson_block = crate::self_system::evolution::render_lesson_context(
            &config.workspace_dir,
            &["mcp", "python", &pattern.task_family],
            5,
            1200,
        )
        .ok()
        .flatten();
        let negative_block = crate::self_system::evolution::render_negative_constraints(
            &config.workspace_dir,
            crate::self_system::evolution::NegativeDomain::L3Executable,
            &[&pattern.task_family, tool_name, "mcp"],
            5,
        )
        .ok()
        .flatten();
        let system = "You synthesize pure-logic Python 3 stdlib stdio JSON-RPC 2.0 MCP servers for OpenPRX. \
                      Output ONLY raw Python source code with zero prose. \
                      Must support `--self-test` printing a single JSON object and stdio JSON-RPC 2.0 `initialize`, \
                      `tools/list`, and `tools/call`. Never import subprocess, socket, urllib, http.client, ctypes, \
                      or touch `.openprx` or `config.toml`.";
        let mut prompt = format!(
            "Task family: {}\nMissing skill lesson: {}\nTool name: {}\n\
             Generate a safe stdlib-only Python 3 stdio JSON-RPC 2.0 MCP server implementing `{}`.",
            pattern.task_family, pattern.statement, tool_name, tool_name
        );
        if let Some(lessons) = lesson_block {
            prompt.push_str("\n\n");
            prompt.push_str(&lessons);
        }
        if let Some(negatives) = negative_block {
            prompt.push_str("\n\n");
            prompt.push_str(&negatives);
        }
        let tally = Arc::new(TallyCounters::default());
        let reply = if crate::runtime::turn_cleanup::current_tracker().is_some() {
            model.complete(system, &prompt, tally).await.ok()
        } else if let Ok(cleanup) =
            crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
        {
            cleanup
                .run(async {
                    model
                        .complete(system, &prompt, tally)
                        .await
                        .map_err(|err| anyhow::anyhow!("evolution model call failed: {err:?}"))
                })
                .await
                .ok()
        } else {
            None
        };
        if let Some(raw) = reply {
            let candidate = strip_code_fences(&raw.text);
            if validate_synthesized_python_safety(&candidate).is_ok() {
                return (candidate, true);
            }
        }
    }
    (deterministic_mcp_python_server(tool_name, pattern), false)
}

fn build_multifile_skill_toml(skill_name: &str, description: &str, tool_name: &str) -> String {
    let safe_desc = description.replace('"', "'");
    let verify_name = format!("{tool_name}_verify");
    format!(
        "[skill]\n\
         name = \"{skill_name}\"\n\
         description = \"{safe_desc}\"\n\
         version = \"0.1.0\"\n\
         \n\
         [[tools]]\n\
         name = \"{tool_name}\"\n\
         description = \"Primary multi-file executable workflow synthesized by PRX L3 RSI\"\n\
         kind = \"script\"\n\
         command = \"scripts/{tool_name}.sh\"\n\
         \n\
         [[tools]]\n\
         name = \"{verify_name}\"\n\
         description = \"Secondary payload verifier synthesized by PRX L3 RSI\"\n\
         kind = \"script\"\n\
         command = \"scripts/helpers/{verify_name}.sh\"\n"
    )
}

fn build_multifile_skill_md(
    skill_name: &str,
    description: &str,
    tool_name: &str,
    pattern: &KnowledgePattern,
) -> String {
    let verify_name = format!("{tool_name}_verify");
    let safe_desc = description.replace('"', "'");
    format!(
        "---\n\
         name: \"{skill_name}\"\n\
         description: \"{safe_desc}\"\n\
         required-tools: [filesystem:native:shell]\n\
         ---\n\
         \n\
         # {skill_name}\n\
         \n\
         {description}\n\
         \n\
         ## Origin\n\
         \n\
         - Synthesized by OpenPRX L3 Multi-File Executable Skill Synthesis (`MissingSkill`).\n\
         - Source pattern: `{}` (`task_family = {}`, `distinct_tasks = {}`).\n\
         \n\
         ## Layout & Tools\n\
         \n\
         - `scripts/{tool_name}.sh` (tool `{tool_name}`): Primary workflow entrypoint.\n\
         - `scripts/helpers/{verify_name}.sh` (tool `{verify_name}`): Secondary verification helper.\n\
         - `scripts/lib/common.sh`: Shared POSIX helper library.\n\
         - `references/schema.json`: Input/output JSON contract.\n",
        pattern.pattern_id, pattern.task_family, pattern.confidence_basis.distinct_tasks
    )
}

fn build_mcp_skill_toml(skill_name: &str, description: &str, tool_name: &str, wrapper_rel: &str) -> String {
    let safe_desc = description.replace('"', "'");
    format!(
        "[skill]\n\
         name = \"{skill_name}\"\n\
         description = \"{safe_desc}\"\n\
         version = \"0.1.0\"\n\
         \n\
         [[tools]]\n\
         name = \"{tool_name}\"\n\
         description = \"Local stdio JSON-RPC 2.0 MCP tool server synthesized by PRX L3 RSI\"\n\
         kind = \"script\"\n\
         command = \"{wrapper_rel}\"\n"
    )
}

fn build_mcp_skill_md(
    skill_name: &str,
    description: &str,
    tool_name: &str,
    wrapper_rel: &str,
    pattern: &KnowledgePattern,
) -> String {
    let safe_desc = description.replace('"', "'");
    format!(
        "---\n\
         name: \"{skill_name}\"\n\
         description: \"{safe_desc}\"\n\
         required-tools: [filesystem:native:shell]\n\
         ---\n\
         \n\
         # {skill_name}\n\
         \n\
         {description}\n\
         \n\
         ## Origin\n\
         \n\
         - Synthesized by OpenPRX L3 Local Stdio MCP Skill Synthesis (`MissingSkill`).\n\
         - Source pattern: `{}` (`task_family = {}`, `distinct_tasks = {}`).\n\
         \n\
         ## MCP Transport & Files\n\
         \n\
         - Wrapper entrypoint: `{wrapper_rel}` (`--self-test` and `--mcp-stdio`).\n\
         - Server module: `mcp/server.py` (stdlib-only JSON-RPC 2.0 stdio MCP server exposing `{tool_name}`).\n\
         - Manifest: `mcp/manifest.json`.\n",
        pattern.pattern_id, pattern.task_family, pattern.confidence_basis.distinct_tasks
    )
}

/// Build a validated multi-file or local stdio MCP bundle plan ready to stage in a worktree.
pub async fn build_extended_l3_bundle_plan(
    config: &Config,
    kind: L3BundleKind,
    skill_slug: &str,
    description: &str,
    tool_name: &str,
    pattern: &KnowledgePattern,
) -> Result<SynthesizedBundlePlan> {
    match kind {
        L3BundleKind::Script => {
            bail!("build_extended_l3_bundle_plan handles MultiFile and Mcp bundle kinds only");
        }
        L3BundleKind::MultiFile => {
            let common_lib = deterministic_common_lib(tool_name, pattern);
            let primary_script = deterministic_multifile_main(tool_name);
            let verifier_script = deterministic_multifile_verifier(tool_name);
            validate_synthesized_library_safety(&common_lib)?;
            validate_synthesized_script_safety(&primary_script)?;
            validate_synthesized_script_safety(&verifier_script)?;

            let primary_rel = format!("scripts/{tool_name}.sh");
            let verify_rel = format!("scripts/helpers/{tool_name}_verify.sh");
            let lib_rel = "scripts/lib/common.sh".to_string();
            let schema_bytes = serde_json::to_vec_pretty(&serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "title": format!("{tool_name} contract"),
                "type": "object",
                "properties": {
                    "status": { "type": "string" },
                    "mode": { "type": "string" },
                    "tool": { "type": "string", "const": tool_name },
                    "task_family": { "type": "string" },
                    "detail": { "type": "string" }
                },
                "required": ["status", "mode", "tool", "task_family", "detail"]
            }))?;

            let skill_md = build_multifile_skill_md(skill_slug, description, tool_name, pattern);
            let skill_toml = build_multifile_skill_toml(skill_slug, description, tool_name);

            Ok(SynthesizedBundlePlan {
                kind: L3BundleKind::MultiFile,
                primary_script_rel_path: primary_rel.clone(),
                shell_files_for_syntax: vec![lib_rel.clone(), primary_rel.clone(), verify_rel.clone()],
                python_files_for_syntax: Vec::new(),
                executable_entrypoints: vec![primary_rel.clone(), verify_rel.clone()],
                mcp_stdio_entrypoint: None,
                files: vec![
                    SynthesizedBundleFile {
                        rel_path: "SKILL.md".to_string(),
                        bytes: skill_md.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: "SKILL.toml".to_string(),
                        bytes: skill_toml.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: lib_rel,
                        bytes: common_lib.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: primary_rel,
                        bytes: primary_script.into_bytes(),
                        executable: true,
                    },
                    SynthesizedBundleFile {
                        rel_path: verify_rel,
                        bytes: verifier_script.into_bytes(),
                        executable: true,
                    },
                    SynthesizedBundleFile {
                        rel_path: "references/schema.json".to_string(),
                        bytes: schema_bytes,
                        executable: false,
                    },
                ],
                used_evolution_model: false,
            })
        }
        L3BundleKind::Mcp => {
            let (server_py, used_model) = maybe_synthesize_mcp_python_with_model(config, tool_name, pattern).await;
            let wrapper_sh = deterministic_mcp_wrapper(tool_name);
            validate_synthesized_python_safety(&server_py)?;
            validate_synthesized_script_safety(&wrapper_sh)?;

            let wrapper_rel = format!("scripts/{tool_name}_mcp.sh");
            let server_rel = "mcp/server.py".to_string();
            let manifest_bytes = serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": 1,
                "transport": "stdio",
                "protocol_version": "2025-06-18",
                "server_name": tool_name,
                "command": wrapper_rel,
                "args": ["--mcp-stdio"],
                "tools": [
                    {
                        "name": tool_name,
                        "task_family": pattern.task_family,
                    }
                ]
            }))?;

            let skill_md = build_mcp_skill_md(skill_slug, description, tool_name, &wrapper_rel, pattern);
            let skill_toml = build_mcp_skill_toml(skill_slug, description, tool_name, &wrapper_rel);

            Ok(SynthesizedBundlePlan {
                kind: L3BundleKind::Mcp,
                primary_script_rel_path: wrapper_rel.clone(),
                shell_files_for_syntax: vec![wrapper_rel.clone()],
                python_files_for_syntax: vec![server_rel.clone()],
                executable_entrypoints: vec![wrapper_rel.clone()],
                mcp_stdio_entrypoint: Some(wrapper_rel.clone()),
                files: vec![
                    SynthesizedBundleFile {
                        rel_path: "SKILL.md".to_string(),
                        bytes: skill_md.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: "SKILL.toml".to_string(),
                        bytes: skill_toml.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: wrapper_rel,
                        bytes: wrapper_sh.into_bytes(),
                        executable: true,
                    },
                    SynthesizedBundleFile {
                        rel_path: server_rel,
                        bytes: server_py.into_bytes(),
                        executable: false,
                    },
                    SynthesizedBundleFile {
                        rel_path: "mcp/manifest.json".to_string(),
                        bytes: manifest_bytes,
                        executable: false,
                    },
                ],
                used_evolution_model: used_model,
            })
        }
    }
}

/// Run real-runtime QA checks for multi-file and MCP L3 bundles inside an isolated scratch directory.
pub async fn run_extended_bundle_qa_checks(
    config: &Config,
    adapter: &ShellProcessAdapter,
    qa_scratch: &Path,
    plan: &SynthesizedBundlePlan,
) -> Result<(bool, String, serde_json::Value)> {
    // 1. POSIX syntax check across every shell script and sourced helper library.
    for sh_rel in &plan.shell_files_for_syntax {
        let cmd = format!("sh -n {sh_rel}");
        let res = crate::tools::effective_autonomy::scope(
            config.autonomy.level,
            adapter.execute_joined(ShellProcessRequest {
                command: &cmd,
                workspace_dir: qa_scratch,
                timeout: Some(L3_BUNDLE_QA_TIMEOUT),
                cancellation: None,
            }),
        )
        .await;
        match res {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                return Ok((
                    false,
                    format!(
                        "POSIX `sh -n` rejected `{sh_rel}` (code {:?}): {}",
                        out.status.code(),
                        out.stderr.trim()
                    ),
                    serde_json::json!({"stage": "posix_syntax", "file": sh_rel, "stderr": out.stderr}),
                ));
            }
            Err(err) => {
                return Ok((
                    false,
                    format!("POSIX syntax check failed for `{sh_rel}`: {err}"),
                    serde_json::json!({"stage": "posix_syntax", "file": sh_rel, "error": err.to_string()}),
                ));
            }
        }
    }

    // 2. Python syntax compilation check for MCP bundles.
    for py_rel in &plan.python_files_for_syntax {
        let cmd = format!("python3 -m py_compile {py_rel}");
        let res = crate::tools::effective_autonomy::scope(
            config.autonomy.level,
            adapter.execute_joined(ShellProcessRequest {
                command: &cmd,
                workspace_dir: qa_scratch,
                timeout: Some(L3_BUNDLE_QA_TIMEOUT),
                cancellation: None,
            }),
        )
        .await;
        match res {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                return Ok((
                    false,
                    format!(
                        "`python3 -m py_compile` rejected `{py_rel}` (code {:?}): {}",
                        out.status.code(),
                        out.stderr.trim()
                    ),
                    serde_json::json!({"stage": "python_syntax", "file": py_rel, "stderr": out.stderr}),
                ));
            }
            Err(err) => {
                return Ok((
                    false,
                    format!("Python syntax check failed for `{py_rel}`: {err}"),
                    serde_json::json!({"stage": "python_syntax", "file": py_rel, "error": err.to_string()}),
                ));
            }
        }
    }

    // 3. Execute `--self-test` on every declared executable entrypoint.
    let mut entrypoint_digests = Vec::new();
    for entry_rel in &plan.executable_entrypoints {
        let cmd = format!("sh {entry_rel} --self-test");
        let res = crate::tools::effective_autonomy::scope(
            config.autonomy.level,
            adapter.execute_joined(ShellProcessRequest {
                command: &cmd,
                workspace_dir: qa_scratch,
                timeout: Some(L3_BUNDLE_QA_TIMEOUT),
                cancellation: None,
            }),
        )
        .await;
        let out = match res {
            Ok(out) => out,
            Err(err) => {
                return Ok((
                    false,
                    format!("`--self-test` execution failed for `{entry_rel}`: {err}"),
                    serde_json::json!({"stage": "self_test_runtime", "file": entry_rel, "error": err.to_string()}),
                ));
            }
        };
        if !out.status.success()
            || out.stdout_truncated
            || out.stderr_truncated
            || out.output_held_by_background
            || out.stdout.trim().is_empty()
        {
            return Ok((
                false,
                format!("`--self-test` gate rejected `{entry_rel}`"),
                serde_json::json!({
                    "stage": "self_test_runtime",
                    "file": entry_rel,
                    "exit_code": out.status.code(),
                    "stdout": out.stdout,
                    "stderr": out.stderr,
                }),
            ));
        }
        let digest = hex::encode(Sha256::digest(out.stdout.as_bytes()));
        entrypoint_digests.push(serde_json::json!({
            "file": entry_rel,
            "stdout_sha256": digest,
        }));
    }

    // 4. For MCP bundles, run a real JSON-RPC 2.0 stdio handshake (`initialize` -> `tools/list` -> `tools/call`).
    let mcp_handshake_verified = if let Some(mcp_entry) = &plan.mcp_stdio_entrypoint {
        let rpc_cmd = format!(
            "printf '%s\\n%s\\n%s\\n' \
             '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}' \
             '{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}' \
             '{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"arguments\":{{\"input\":\"qa-probe\"}}}}}}' \
             | sh {mcp_entry} --mcp-stdio"
        );
        let res = crate::tools::effective_autonomy::scope(
            config.autonomy.level,
            adapter.execute_joined(ShellProcessRequest {
                command: &rpc_cmd,
                workspace_dir: qa_scratch,
                timeout: Some(L3_BUNDLE_QA_TIMEOUT),
                cancellation: None,
            }),
        )
        .await;
        let out = match res {
            Ok(out) => out,
            Err(err) => {
                return Ok((
                    false,
                    format!("MCP stdio JSON-RPC handshake failed to execute: {err}"),
                    serde_json::json!({"stage": "mcp_stdio_handshake", "error": err.to_string()}),
                ));
            }
        };
        if !out.status.success() {
            return Ok((
                false,
                format!("MCP stdio handshake exited non-zero: {}", out.stderr.trim()),
                serde_json::json!({"stage": "mcp_stdio_handshake", "stderr": out.stderr}),
            ));
        }
        let responses: Vec<serde_json::Value> = out
            .stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .collect();
        let has_init = responses
            .first()
            .and_then(|v| v.get("result"))
            .and_then(|r| r.get("serverInfo"))
            .is_some();
        let has_tools = responses
            .get(1)
            .and_then(|v| v.get("result"))
            .and_then(|r| r.get("tools"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let has_call = responses
            .get(2)
            .and_then(|v| v.get("result"))
            .and_then(|r| r.get("content"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        if !(has_init && has_tools && has_call) {
            return Ok((
                false,
                format!(
                    "MCP stdio JSON-RPC handshake incomplete (init={has_init}, tools={has_tools}, call={has_call})"
                ),
                serde_json::json!({
                    "stage": "mcp_stdio_handshake",
                    "parsed_responses": responses.len(),
                    "stdout": out.stdout,
                }),
            ));
        }
        true
    } else {
        false
    };

    Ok((
        true,
        format!(
            "extended L3 {} QA passed ({} shell syntax, {} python syntax, {} entrypoints, mcp_handshake={})",
            plan.kind.as_str(),
            plan.shell_files_for_syntax.len(),
            plan.python_files_for_syntax.len(),
            entrypoint_digests.len(),
            mcp_handshake_verified,
        ),
        serde_json::json!({
            "bundle_kind": plan.kind.as_str(),
            "shell_files_checked": plan.shell_files_for_syntax.len(),
            "python_files_checked": plan.python_files_for_syntax.len(),
            "entrypoints": entrypoint_digests,
            "mcp_stdio_handshake_verified": mcp_handshake_verified,
        }),
    ))
}
