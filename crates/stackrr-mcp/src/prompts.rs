//! Workflows as MCP prompts: what a photographer asks for, written out for the agent. Clients
//! list them (Claude Code as slash commands). Personal conventions such as folder names are prompt
//! arguments, so the server code fits any photographer.

use crate::Server;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{PromptMessage, Role};
use rmcp::{prompt, prompt_router};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SortArgs {
    /// The card or folder of shots
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StackArgs {
    /// The card or folder of shots
    pub path: String,
    /// Where results go, default the server's output folder
    pub out: Option<String>,
    /// dng, dng_linear, tiff16, jpeg, ... Default dng for raws
    pub format: Option<String>,
    /// What matters most, in your words: no doubled hairs, no halos, least grain, ...
    pub priorities: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ArchiveArgs {
    /// The card or folder of shots
    pub path: String,
    /// The folder the bracket folders go into
    pub archive: String,
    /// How folders are named and organized, in your words
    pub layout: Option<String>,
}

fn user(text: String) -> Vec<PromptMessage> {
    vec![PromptMessage::new_text(Role::User, text)]
}

#[prompt_router(vis = "pub(crate)")]
impl Server {
    #[prompt(
        name = "sort_card",
        description = "Find the brackets on a card, the odd frames and the broken stacks, and plan what to do with each, without stacking"
    )]
    async fn sort_card(&self, Parameters(a): Parameters<SortArgs>) -> Vec<PromptMessage> {
        user(format!(
            "Here is a card of macro shots: {}\n\
             With the stackrr tools, find every focus bracket and the odd ones out: frames that do not belong to their bracket \
             (duplicates, a flash that did not fire, shots of another scene), brackets that belong together, and brackets where the \
             subject moved. Check uncertain groups on contact sheets. Do not stack or copy anything.\n\
             Give me a plan as a table: bracket, frames, what it shows, what to do (stack all, stack with frames left out, join with \
             another bracket, skip) and why. Keep it short.",
            a.path
        ))
    }

    #[prompt(
        name = "stack_card",
        description = "Stack every bracket on a card as well as it allows: frames left out where they hurt, the best method chosen on crops, results exported with projects"
    )]
    async fn stack_card(&self, Parameters(a): Parameters<StackArgs>) -> Vec<PromptMessage> {
        let out = a.out.map(|o| format!(" into {o}")).unwrap_or_default();
        let format = a.format.unwrap_or_else(|| "DNG for raws".into());
        let priorities = a.priorities.map(|p| format!("What matters most to me: {p}. Set the ranking priorities from it.\n")).unwrap_or_default();
        user(format!(
            "Stack every focus bracket on {path} with stackrr, each as well as it allows.\n\
             {priorities}\
             First scan the card and check the brackets for movement. Skip brackets where the subject moved, or stack their steady \
             runs apart, and say so. Join brackets that continue each other only when the evidence is clear.\n\
             Per bracket: open it, leave out frames that make it worse (sharpest nowhere at the ends, flash misfires, frames that \
             disagree with their neighbors), preview the methods, render the best one or two, and judge them on compare sheets next \
             to the sharpest source frames: doubled hairs, halos, background drawn over the subject, grain. Export the best as \
             {format} with a project{out}.\n\
             At the end, list per bracket what you exported, the method, the frames left out, and what a person should look at.",
            path = a.path
        ))
    }

    #[prompt(
        name = "archive_card",
        description = "Copy the brackets of a card into an archive, one verified folder per bracket with notes and a project, and a catalog"
    )]
    async fn archive_card(&self, Parameters(a): Parameters<ArchiveArgs>) -> Vec<PromptMessage> {
        let layout = a.layout.unwrap_or_else(|| {
            "a folder per year and month of the capture date (YYYY/MM), inside it one folder per bracket named NN-short-description \
             with the next free number, and a catalog.md per month listing every bracket"
                .into()
        });
        user(format!(
            "Archive the focus brackets of {path} into {archive}. Layout: {layout}.\n\
             Start with archive_status on each folder you will write to: continue its numbering and its catalog, and skip brackets \
             archived there already. Scan the card and check the brackets for movement. Copy each bracket with archive_group, with \
             notes for its stack.md: the subject, the verdict (still, unsteady, moved), a recommendation (method, frames to leave \
             out, join or skip) and how it relates to other brackets. Single shots stay where they are. Never delete anything.\n\
             Finish with the catalog notes, then tell me what was archived where and what you were unsure about.",
            path = a.path,
            archive = a.archive
        ))
    }
}
