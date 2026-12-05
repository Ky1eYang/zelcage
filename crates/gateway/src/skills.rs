//! Embedded SEP-2640 (`io.modelcontextprotocol/skills`) skill catalog.
//!
//! Serves versioned `SKILL.md` playbooks, parameter references, and worked examples
//! directly from compiled static strings with SHA-256 integrity digests and zero
//! runtime filesystem I/O.

use std::collections::HashMap;
use std::sync::OnceLock;

use rmcp::ErrorData as McpError;
use rmcp::model::{
    DIRECTORY_MIME_TYPE, GetSkillResult, ListResourceTemplatesResult, ListResourcesResult,
    ListSkillsResult, ReadResourceDirectoryResult, ReadResourceResult, Resource, ResourceContents,
    ResourceTemplate, Skill, SkillFrontmatter, SkillResource, SkillResources,
};
use serde_json::json;

pub const SKILL_SANDBOX_MD: &str = include_str!("../skills/zelcage-sandbox/SKILL.md");
pub const SKILL_PARAMETERS_MD: &str =
    include_str!("../skills/zelcage-sandbox/references/parameters.md");
pub const SKILL_OBSERVABILITY_MD: &str =
    include_str!("../skills/zelcage-sandbox/references/zellij-observability.md");
pub const SKILL_EXAMPLE_MULTI_PANE_MD: &str =
    include_str!("../skills/zelcage-sandbox/examples/multi-pane-dev.md");
pub const SKILL_EXAMPLE_TUI_MD: &str =
    include_str!("../skills/zelcage-sandbox/examples/interactive-tui.md");

pub const SKILL_TROUBLESHOOTING_MD: &str =
    include_str!("../skills/zelcage-troubleshooting/SKILL.md");
pub const SKILL_EXAMPLE_RECOVER_MD: &str =
    include_str!("../skills/zelcage-troubleshooting/examples/recover-stuck-pane.md");

const INDEX_URI: &str = "skill://index.json";
const MARKDOWN_MIME: &str = "text/markdown";
const JSON_MIME: &str = "application/json";

const SANDBOX_SKILL_URI: &str = "skill://zelcage-sandbox/SKILL.md";
const SANDBOX_PARAMS_URI: &str = "skill://zelcage-sandbox/references/parameters.md";
const SANDBOX_OBS_URI: &str = "skill://zelcage-sandbox/references/zellij-observability.md";
const SANDBOX_EX_MULTI_URI: &str = "skill://zelcage-sandbox/examples/multi-pane-dev.md";
const SANDBOX_EX_TUI_URI: &str = "skill://zelcage-sandbox/examples/interactive-tui.md";

const TROUBLE_SKILL_URI: &str = "skill://zelcage-troubleshooting/SKILL.md";
const TROUBLE_EX_RECOVER_URI: &str =
    "skill://zelcage-troubleshooting/examples/recover-stuck-pane.md";

/// Immutable, `OnceLock`-cached catalog of all built-in `zelcage` skills and resources.
#[derive(Debug)]
pub struct EmbeddedSkillCatalog {
    skills: Vec<Skill>,
    by_uri: HashMap<&'static str, usize>,
    listed_resources: Vec<Resource>,
    resource_templates: Vec<ResourceTemplate>,
    files: HashMap<&'static str, &'static str>,
    directories: HashMap<&'static str, Vec<Resource>>,
    index_json: String,
}

static CATALOG: OnceLock<EmbeddedSkillCatalog> = OnceLock::new();

impl EmbeddedSkillCatalog {
    /// Returns the shared process-wide skill catalog initialized once on first access.
    pub fn global() -> &'static Self {
        CATALOG.get_or_init(Self::build)
    }

    /// Answer to `skills/list`. `O(N_skills)` clone of static manifest descriptors.
    pub fn list_skills(&self) -> ListSkillsResult {
        ListSkillsResult::with_all_items(self.skills.clone())
    }

    /// Answer to `skills/get`. O(1) lookup by `SKILL.md` URI.
    pub fn get_skill(&self, uri: &str) -> Result<GetSkillResult, McpError> {
        let Some(&idx) = self.by_uri.get(uri) else {
            return Err(McpError::invalid_params(
                format!("unknown skill {uri}"),
                None,
            ));
        };
        Ok(GetSkillResult::new(self.skills[idx].clone()))
    }

    /// Answer to `resources/list`. Lists `SKILL.md` entrypoints and `skill://index.json`.
    pub fn list_resources(&self) -> ListResourcesResult {
        ListResourcesResult::with_all_items(self.listed_resources.clone())
    }

    /// Answer to `resources/templates/list`.
    pub fn list_resource_templates(&self) -> ListResourceTemplatesResult {
        ListResourceTemplatesResult::with_all_items(self.resource_templates.clone())
    }

    /// Answer to `resources/read`. O(1) lookup returning byte-exact skill contents.
    pub fn read_resource(&self, uri: &str) -> Result<ReadResourceResult, McpError> {
        if uri == INDEX_URI {
            let contents = ResourceContents::text(self.index_json.as_str(), INDEX_URI)
                .with_mime_type(JSON_MIME);
            return Ok(ReadResourceResult::new(vec![contents]));
        }
        let Some(&text) = self.files.get(uri) else {
            return Err(McpError::resource_not_found(uri.to_owned(), None));
        };
        let contents = ResourceContents::text(text, uri).with_mime_type(MARKDOWN_MIME);
        Ok(ReadResourceResult::new(vec![contents]))
    }

    /// Answer to `resources/directory/read`. O(1) directory lookup (tolerates trailing `/`).
    pub fn read_resource_directory(
        &self,
        uri: &str,
    ) -> Result<ReadResourceDirectoryResult, McpError> {
        let normalized = uri.trim_end_matches('/');
        let Some(children) = self.directories.get(normalized) else {
            return Err(McpError::invalid_params(
                format!("not a directory: {uri}"),
                None,
            ));
        };
        Ok(ReadResourceDirectoryResult::with_all_items(
            children.clone(),
        ))
    }

    fn build() -> Self {
        let sandbox_desc = "Operate sandboxed Zellij terminal sessions via zelcage MCP tools with focus-free targeting, structured waits, and human-observable workflows.";
        let trouble_desc = "Diagnose and recover hung panes, wait timeouts, exited shells, cgroup OOM kills, and network-isolated sandbox failures in zelcage.";

        let skills = build_skills(sandbox_desc, trouble_desc);
        let by_uri = index_skills_by_uri(&skills);
        let files = build_file_map();
        let index_json = build_index_json(sandbox_desc, trouble_desc);
        let listed_resources = build_listed_resources(sandbox_desc, trouble_desc, &index_json);
        let resource_templates = vec![
            ResourceTemplate::new("skill://{skill}/{+path}", "skill-file")
                .with_title("Zelcage Skill File")
                .with_description(
                    "Read a SKILL.md, reference doc, or example inside an embedded zelcage skill.",
                )
                .with_mime_type(MARKDOWN_MIME),
        ];
        let directories = build_directories();

        Self {
            skills,
            by_uri,
            listed_resources,
            resource_templates,
            files,
            directories,
            index_json,
        }
    }
}

fn build_skills(sandbox_desc: &str, trouble_desc: &str) -> Vec<Skill> {
    let sandbox_frontmatter = SkillFrontmatter::new("zelcage-sandbox", sandbox_desc)
        .with_field("version", env!("CARGO_PKG_VERSION"))
        .with_field(
            "allowed-tools",
            json!([
                "create_session",
                "close_session",
                "get_topology",
                "snapshot",
                "screenshot",
                "send_input",
                "run_command",
                "action",
                "wait_for"
            ]),
        );
    let mut sandbox_resources = vec![
        SkillResource::from_bytes(SANDBOX_SKILL_URI, SKILL_SANDBOX_MD.as_bytes()),
        SkillResource::from_bytes(SANDBOX_PARAMS_URI, SKILL_PARAMETERS_MD.as_bytes()),
        SkillResource::from_bytes(SANDBOX_OBS_URI, SKILL_OBSERVABILITY_MD.as_bytes()),
        SkillResource::from_bytes(SANDBOX_EX_MULTI_URI, SKILL_EXAMPLE_MULTI_PANE_MD.as_bytes()),
        SkillResource::from_bytes(SANDBOX_EX_TUI_URI, SKILL_EXAMPLE_TUI_MD.as_bytes()),
    ];
    sandbox_resources.sort_by(|a, b| a.uri.cmp(&b.uri));
    let sandbox_skill = Skill::new(
        SANDBOX_SKILL_URI,
        sandbox_frontmatter,
        SkillResources::Files(sandbox_resources),
    );

    let trouble_frontmatter = SkillFrontmatter::new("zelcage-troubleshooting", trouble_desc)
        .with_field("version", env!("CARGO_PKG_VERSION"))
        .with_field(
            "allowed-tools",
            json!([
                "get_topology",
                "snapshot",
                "screenshot",
                "send_input",
                "wait_for",
                "action",
                "create_session",
                "close_session"
            ]),
        );
    let mut trouble_resources = vec![
        SkillResource::from_bytes(TROUBLE_SKILL_URI, SKILL_TROUBLESHOOTING_MD.as_bytes()),
        SkillResource::from_bytes(TROUBLE_EX_RECOVER_URI, SKILL_EXAMPLE_RECOVER_MD.as_bytes()),
    ];
    trouble_resources.sort_by(|a, b| a.uri.cmp(&b.uri));
    let trouble_skill = Skill::new(
        TROUBLE_SKILL_URI,
        trouble_frontmatter,
        SkillResources::Files(trouble_resources),
    );

    let mut skills = vec![sandbox_skill, trouble_skill];
    skills.sort_by(|a, b| a.uri.cmp(&b.uri));
    skills
}

fn index_skills_by_uri(skills: &[Skill]) -> HashMap<&'static str, usize> {
    let mut by_uri = HashMap::with_capacity(skills.len());
    for (idx, skill) in skills.iter().enumerate() {
        let key: &'static str = match skill.uri.as_str() {
            SANDBOX_SKILL_URI => SANDBOX_SKILL_URI,
            TROUBLE_SKILL_URI => TROUBLE_SKILL_URI,
            _ => continue,
        };
        by_uri.insert(key, idx);
    }
    by_uri
}

fn build_file_map() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        (SANDBOX_SKILL_URI, SKILL_SANDBOX_MD),
        (SANDBOX_PARAMS_URI, SKILL_PARAMETERS_MD),
        (SANDBOX_OBS_URI, SKILL_OBSERVABILITY_MD),
        (SANDBOX_EX_MULTI_URI, SKILL_EXAMPLE_MULTI_PANE_MD),
        (SANDBOX_EX_TUI_URI, SKILL_EXAMPLE_TUI_MD),
        (TROUBLE_SKILL_URI, SKILL_TROUBLESHOOTING_MD),
        (TROUBLE_EX_RECOVER_URI, SKILL_EXAMPLE_RECOVER_MD),
    ])
}

fn build_index_json(sandbox_desc: &str, trouble_desc: &str) -> String {
    let index_val = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "skills": [
            {
                "name": "zelcage-sandbox",
                "description": sandbox_desc,
                "uri": SANDBOX_SKILL_URI,
                "files": [
                    SANDBOX_SKILL_URI,
                    SANDBOX_PARAMS_URI,
                    SANDBOX_OBS_URI,
                    SANDBOX_EX_MULTI_URI,
                    SANDBOX_EX_TUI_URI,
                ]
            },
            {
                "name": "zelcage-troubleshooting",
                "description": trouble_desc,
                "uri": TROUBLE_SKILL_URI,
                "files": [
                    TROUBLE_SKILL_URI,
                    TROUBLE_EX_RECOVER_URI,
                ]
            }
        ]
    });
    serde_json::to_string_pretty(&index_val).unwrap_or_else(|_| "{}".into())
}

fn build_listed_resources(
    sandbox_desc: &str,
    trouble_desc: &str,
    index_json: &str,
) -> Vec<Resource> {
    let mut listed = vec![
        Resource::new(INDEX_URI, "skill-index")
            .with_title("Zelcage Skills Catalog Index")
            .with_description(
                "Lightweight index of all embedded zelcage skills and companion references/examples.",
            )
            .with_mime_type(JSON_MIME)
            .with_size(byte_len(index_json.as_bytes())),
        file_resource(
            SANDBOX_SKILL_URI,
            "zelcage-sandbox",
            sandbox_desc,
            SKILL_SANDBOX_MD,
        ),
        file_resource(
            TROUBLE_SKILL_URI,
            "zelcage-troubleshooting",
            trouble_desc,
            SKILL_TROUBLESHOOTING_MD,
        ),
    ];
    listed.sort_by(|a, b| a.uri.cmp(&b.uri));
    listed
}

fn build_directories() -> HashMap<&'static str, Vec<Resource>> {
    HashMap::from([
        (
            "skill://zelcage-sandbox",
            vec![
                file_resource(
                    SANDBOX_SKILL_URI,
                    "SKILL.md",
                    "Core zelcage Zellij orchestration skill",
                    SKILL_SANDBOX_MD,
                ),
                dir_resource("skill://zelcage-sandbox/examples", "examples"),
                dir_resource("skill://zelcage-sandbox/references", "references"),
            ],
        ),
        (
            "skill://zelcage-sandbox/references",
            vec![
                file_resource(
                    SANDBOX_PARAMS_URI,
                    "parameters.md",
                    "Shared parameter reference (IDs, WaitConfig, keys)",
                    SKILL_PARAMETERS_MD,
                ),
                file_resource(
                    SANDBOX_OBS_URI,
                    "zellij-observability.md",
                    "Zellij layout and human-observability rules",
                    SKILL_OBSERVABILITY_MD,
                ),
            ],
        ),
        (
            "skill://zelcage-sandbox/examples",
            vec![
                file_resource(
                    SANDBOX_EX_TUI_URI,
                    "interactive-tui.md",
                    "Driving interactive REPLs and TUIs with send_input",
                    SKILL_EXAMPLE_TUI_MD,
                ),
                file_resource(
                    SANDBOX_EX_MULTI_URI,
                    "multi-pane-dev.md",
                    "Visible multi-pane server + test workflow",
                    SKILL_EXAMPLE_MULTI_PANE_MD,
                ),
            ],
        ),
        (
            "skill://zelcage-troubleshooting",
            vec![
                file_resource(
                    TROUBLE_SKILL_URI,
                    "SKILL.md",
                    "Troubleshooting stuck panes, timeouts, and sandbox limits",
                    SKILL_TROUBLESHOOTING_MD,
                ),
                dir_resource("skill://zelcage-troubleshooting/examples", "examples"),
            ],
        ),
        (
            "skill://zelcage-troubleshooting/examples",
            vec![file_resource(
                TROUBLE_EX_RECOVER_URI,
                "recover-stuck-pane.md",
                "Step-by-step recovery for a hung pane",
                SKILL_EXAMPLE_RECOVER_MD,
            )],
        ),
    ])
}

fn byte_len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

fn dir_resource(uri: &str, name: &str) -> Resource {
    Resource::new(uri, name).with_mime_type(DIRECTORY_MIME_TYPE)
}

fn file_resource(uri: &str, name: &str, description: &str, content: &str) -> Resource {
    Resource::new(uri, name)
        .with_description(description)
        .with_mime_type(MARKDOWN_MIME)
        .with_size(byte_len(content.as_bytes()))
}
