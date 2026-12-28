use std::path::PathBuf;

use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, ParentElement, SharedString, Styled, Task, Window, div,
    prelude::*,
};
use soprano_launch::setup::{AgentSetup, Inventory};
use soprano_ui::SopranoTheme;
use soprano_ui::button::{Button, ButtonSize, ButtonVariant};
use soprano_ui::controls::TextInput;

use crate::form::Form;
use crate::view::{SettingsEvent, SettingsView};

#[derive(Default)]
pub(crate) struct LibraryPage {
    inventory: Option<Result<Inventory, String>>,
    pub(crate) has_import_notes: bool,
    importing: bool,
    messages: Vec<String>,
    read_task: Option<Task<()>>,
}

impl SettingsView {
    fn library(&self) -> AgentSetup {
        AgentSetup::beside(self.store.file_path())
    }

    pub(crate) fn read_library(&mut self, cx: &mut Context<Self>) {
        let library = self.library();
        let read = cx.background_spawn(async move {
            if !library.root.exists() {
                return (None, false);
            }
            let inventory = Some(library.inventory().map_err(|e| format!("{e:#}")));
            let has_import_notes = library.root.join("import-notes.txt").is_file();
            (inventory, has_import_notes)
        });
        self.library_page.read_task = Some(cx.spawn(async move |this, cx| {
            let (inventory, has_import_notes) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.library_page.inventory = inventory;
                this.library_page.has_import_notes = has_import_notes;
                cx.notify();
            });
        }));
    }

    fn create_library(&mut self, import: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.library_page.importing {
            return;
        }
        self.library_page.importing = true;
        self.library_page.messages.clear();
        cx.notify();
        let library = self.library();
        let task = cx.background_spawn(async move {
            let home = import.then(soprano_platform::paths::home_dir);
            library.create(home.as_deref())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.library_page.importing = false;
                match result {
                    Ok(report) => {
                        this.library_page.messages = report.notes;
                        if !this.store.write(true, &["sharedAgentSetup"]) {
                            this.library_page
                                .messages
                                .push("The library was created. Enabling it in settings.json failed.".into());
                        }
                    }
                    Err(error) => this.library_page.messages.push(format!("{error:#}")),
                }
                this.read_library(cx);
                this.reload(window, cx);
            });
        })
        .detach();
    }

    fn edit_button(&self, id: String, path: PathBuf, cx: &mut Context<Self>) -> Button {
        Button::new(SharedString::from(id), "Edit").size(ButtonSize::Sm).on_click(
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(SettingsEvent::EditLibraryFile(path.clone()))
            }),
        )
    }

    pub(crate) fn agent_setup_page(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let form = Form::new(t);
        let mut sections = Vec::new();
        let library = self.library();
        let enabled = self.snapshot.resolved.settings.shared_agent_setup;
        let has_library = self.library_page.inventory.is_some();
        let source = if has_library {
            let toggle = Button::new("shared-setup-toggle", if enabled { "Turn off" } else { "Turn on" })
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.store.write(!enabled, &["sharedAgentSetup"]) {
                        this.reload(window, cx);
                    }
                }));
            form.row("Use shared setup for local agents")
                .description("Applies when Soprano starts or resumes an agent in a terminal or Chat UI.")
                .control(toggle)
                .render(t)
        } else {
            let import = Button::new(
                "shared-setup-import",
                if self.library_page.importing { "Importing…" } else { "Import setup" },
            )
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Primary)
            .disabled(self.library_page.importing)
            .on_click(cx.listener(|this, _, window, cx| this.create_library(true, window, cx)));
            let empty = Button::new("shared-setup-empty", "Start empty")
                .size(ButtonSize::Sm)
                .disabled(self.library_page.importing)
                .on_click(cx.listener(|this, _, window, cx| this.create_library(false, window, cx)));
            form.row("Create your shared setup").description("Import local skills, MCP definitions and agent instructions, or start with an empty library.")
                .control(form.controls(vec![empty.into_any_element(), import.into_any_element()])).render(t)
        };
        sections.push(form.group(vec![source]).into_any_element());
        let mut messages = self.library_page.messages.clone();
        if let Some(Err(error)) = &self.library_page.inventory {
            messages.push(error.clone());
        }
        if !messages.is_empty() {
            sections.push(
                form.callout(
                    t.approval,
                    "Library details",
                    messages.into_iter().map(|s| (s.into(), t.foreground)).collect(),
                    None,
                )
                .into_any_element(),
            );
        }
        if !has_library {
            return sections;
        }
        let refresh = Button::new("setup-reload", "Refresh").size(ButtonSize::Sm).on_click(cx.listener(
            |this, _, _, cx| {
                this.read_library(cx);
            },
        ));
        sections.push(form.section("Library").rows(vec![
                form.row("Shared instructions")
                    .description("Repository instructions apply within their own directories.")
                    .control(self.edit_button("setup-edit-instructions".into(), library.instructions(), cx))
                    .render(t),
                form.row("MCP configuration")
                    .description("Add connections or edit their commands and environment in mcp.json.")
                    .control(self.edit_button("setup-edit-mcp".into(), library.tools(), cx))
                    .render(t),
                form.row("Location")
                    .description(soprano_platform::paths::abbreviate_home(&library.root))
                    .control(refresh)
                    .render(t),
            ]));
        if self.library_page.has_import_notes {
            let notes = library.root.join("import-notes.txt");
            sections.push(
                form.group(vec![
                    form.row("Import notes")
                        .control(self.edit_button("setup-edit-import-notes".into(), notes, cx))
                        .render(t),
                ])
                .into_any_element(),
            );
        }
        if let Some(Ok(inventory)) = &self.library_page.inventory {
            let servers = inventory
                .servers
                .iter()
                .map(|(name, enabled)| {
                    let name = name.clone();
                    let enabled = *enabled;
                    let toggle = Button::new(
                        SharedString::from(format!("setup-server-{name}")),
                        if enabled { "Stop sharing" } else { "Share" },
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener({
                        let name = name.clone();
                        move |this, _, _, cx| match this.library().set_server_enabled(&name, !enabled) {
                            Ok(()) => this.read_library(cx),
                            Err(error) => {
                                this.library_page.messages = vec![format!("{error:#}")];
                                cx.notify();
                            }
                        }
                    }));
                    form.row(name).control(toggle).render(t)
                })
                .collect::<Vec<_>>();
            if !servers.is_empty() {
                sections.push(form.section("MCP servers").count(servers.len()).rows(servers));
            }
            let mut rows = vec![
                form.row("New skill")
                    .control(form.controls(vec![
                            div()
                                .w(t.z(160.))
                                .child(TextInput::new(&self.skill_name_input).small())
                                .into_any_element(),
                            Button::new("setup-create-skill", "Add")
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let name = this.skill_name_input.read(cx).value().to_string();
                                    match this.library().new_skill(name.trim()) {
                                        Ok(path) => {
                                            this.skill_name_input
                                                .update(cx, |field, cx| field.set_value("", window, cx));
                                            this.read_library(cx);
                                            cx.emit(SettingsEvent::EditLibraryFile(path));
                                        }
                                        Err(error) => {
                                            this.library_page.messages = vec![format!("{error:#}")];
                                            cx.notify();
                                        }
                                    }
                                }))
                                .into_any_element(),
                        ]))
                    .render(t),
            ];
            for skill in &inventory.skills {
                rows.push(
                    form.row(skill.clone())
                        .control(self.edit_button(
                            format!("setup-edit-skill-{skill}"),
                            library.skills().join(skill).join("SKILL.md"),
                            cx,
                        ))
                        .render(t),
                );
            }
            sections.push(form.section("Skills").count(inventory.skills.len()).rows(rows));
        }
        sections.push(form.section("Agent support").rows(vec![
            form.row("Claude Code, Codex and omp").description("Native skills, MCP servers and shared instructions.").render(t),
            form.row("Antigravity").description("Shared workspace skills, MCP servers and instructions.").render(t),
            form.row("OpenCode").description("Local configuration in Chat UI and a private terminal server on OpenCode 2.").render(t),
            form.row("Hermes").description("Local profiles receive MCP servers and skill file references. Externally managed profiles use their administrator’s configuration.").render(t),
        ]));
        sections
    }
}
