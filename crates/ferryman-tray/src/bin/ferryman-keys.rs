//! Ferryman Keys: a window to give Ferryman a key (an API key, a token) without a command line.
//!
//! Josh, 21 Nov 2026: "i need a gui to give the api key ... i do not want to work in command
//! line". The value goes from this window straight into the project's sealed vault
//! (`ferryman_channel::secrets::set_secret`), sealed to the agents ticked below and signed
//! by this machine. It is never written to a file in the clear, never logged, and the box is
//! emptied as soon as it is saved. The list shows names only, never values.

#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

use eframe::egui;
use ferryman_channel::ProjectRoute;

struct Project {
    id: String,
    route: ProjectRoute,
}

struct App {
    projects: Vec<Project>,
    selected: usize,
    name: String,
    value: String,
    recipients: Vec<(String, bool)>,
    saved: Vec<String>,
    saved_names: Vec<String>,
    /// A name the operator was warned already exists; a second Save replaces it.
    confirm_replace: Option<String>,
    message: Option<(bool, String)>,
}

fn load_projects() -> Vec<Project> {
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return Vec::new();
    };
    let mut out: Vec<Project> = root
        .projects()
        .into_iter()
        .filter_map(|entry| {
            let repo = entry.repo?;
            let route = ferryman_channel::route_for(&repo).ok()?;
            Some(Project {
                id: entry.project_id,
                route,
            })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

impl App {
    fn new() -> Self {
        let projects = load_projects();
        let selected = projects
            .iter()
            .position(|p| p.id == "ferryman")
            .unwrap_or(0);
        let mut app = Self {
            projects,
            selected,
            name: String::new(),
            value: String::new(),
            recipients: Vec::new(),
            saved: Vec::new(),
            saved_names: Vec::new(),
            confirm_replace: None,
            message: None,
        };
        app.reload();
        app
    }

    /// Who can receive a sealed key in the selected project, and what is already there.
    fn reload(&mut self) {
        self.recipients.clear();
        self.saved.clear();
        self.saved_names.clear();
        let Some(project) = self.projects.get(self.selected) else {
            return;
        };
        if let Ok(roster) = ferryman_channel::read_agent_roster(&project.route.communications) {
            for agent in roster.iter().filter(|a| a.encryption_key.is_some()) {
                // The machines' own workers by default: they are what uses a key.
                let tick = agent.name.ends_with("-swarm");
                self.recipients.push((agent.name.clone(), tick));
            }
        }
        if let Ok(list) = ferryman_channel::secrets::list_secrets(&project.route) {
            for s in list {
                self.saved_names.push(s.name.clone());
                self.saved.push(format!(
                    "{}   (for {})   {}",
                    s.name,
                    s.recipients.join(", "),
                    s.created_at
                ));
            }
        }
    }

    fn save(&mut self) {
        let Some(project) = self.projects.get(self.selected) else {
            self.message = Some((false, "No project found on this machine.".into()));
            return;
        };
        // Forgiving: any case, spaces or dashes become the stored form (DEEPSEEK_API_KEY).
        let name: String = self
            .name
            .trim()
            .to_uppercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.name = name.clone();
        if !name_ok(&name) {
            self.message = Some((false, "The name must be a label like DEEPSEEK_API_KEY (capitals, digits, _). Put the key itself in the box below, not here.".into()));
            return;
        }
        let value = self.value.trim().to_string();
        if value.len() < 8 {
            self.message = Some((false, "Paste the key in the Key box first.".into()));
            return;
        }
        let to: Vec<String> = self
            .recipients
            .iter()
            .filter(|(_, on)| *on)
            .map(|(n, _)| n.clone())
            .collect();
        if to.is_empty() {
            self.message = Some((
                false,
                "Tick at least one machine that may use this key.".into(),
            ));
            return;
        }
        // Never replace a key without saying so: a name that already exists is only replaced on a second Save.
        if self.saved_names.iter().any(|n| n == &name)
            && self.confirm_replace.as_deref() != Some(name.as_str())
        {
            self.confirm_replace = Some(name.clone());
            self.message = Some((
                false,
                format!(
                    "{name} already exists in {}. Saving replaces it, and whatever uses it gets the new key. Click Save again to replace it, or change the name.",
                    project.id
                ),
            ));
            return;
        }
        self.confirm_replace = None;
        let route = &project.route;
        let result = ferryman_ops::identity::resolve(None, &route.attachment)
            .and_then(|me| {
                ferryman_channel::AgentIdentity::load_existing(&me, &route.attachment)?
                    .ok_or_else(|| anyhow::anyhow!("this machine has no signing key for {me}"))
            })
            .and_then(|signer| {
                ferryman_channel::secrets::set_secret(route, &signer, &name, &value, &to)
            });
        self.value.clear();
        match result {
            Ok(_) => {
                self.message = Some((
                    true,
                    format!(
                        "Saved. {name} is sealed for {} in {}. It reaches the other machines on its own.",
                        to.join(", "),
                        project.id
                    ),
                ));
                self.reload();
            }
            Err(e) => {
                // Errors never contain the value: set_secret only ever sees it as bytes to seal.
                self.message = Some((false, format!("Not saved: {e}")));
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Give Ferryman a key");
            ui.label("The key is sealed into the project's vault. Only the machines you tick can open it.");
            ui.add_space(10.0);
            if self.projects.is_empty() {
                ui.colored_label(egui::Color32::LIGHT_RED, "No Ferryman projects found on this machine.");
                return;
            }
            let before = self.selected;
            egui::ComboBox::from_label("Project")
                .selected_text(self.projects[self.selected].id.clone())
                .show_ui(ui, |ui| {
                    for (i, p) in self.projects.iter().enumerate() {
                        ui.selectable_value(&mut self.selected, i, p.id.clone());
                    }
                });
            if self.selected != before {
                self.reload();
            }
            ui.add_space(6.0);
            ui.label("Name (a label, not the key)");
            ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("for example DEEPSEEK_API_KEY").desired_width(f32::INFINITY));
            ui.add_space(6.0);
            ui.label("Key");
            ui.add(egui::TextEdit::singleline(&mut self.value).password(true).hint_text("paste the key here").desired_width(f32::INFINITY));
            ui.add_space(6.0);
            ui.label("Who may use it");
            for (name, on) in &mut self.recipients {
                ui.checkbox(on, name.as_str());
            }
            if self.recipients.is_empty() {
                ui.label("No machine in this project can receive keys yet.");
            }
            ui.add_space(10.0);
            if ui.add_sized([120.0, 32.0], egui::Button::new("Save")).clicked() {
                self.save();
            }
            if let Some((ok, text)) = &self.message {
                ui.add_space(6.0);
                let color = if *ok { egui::Color32::LIGHT_GREEN } else { egui::Color32::LIGHT_RED };
                ui.colored_label(color, text);
            }
            ui.add_space(14.0);
            ui.separator();
            ui.label("Keys already in this project (names only; click one to replace it)");
            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                if self.saved.is_empty() {
                    ui.label("none yet");
                }
                // Click a key to fill its name in, for replacing it.
                let mut pick = None;
                for (i, line) in self.saved.iter().enumerate() {
                    if ui.selectable_label(false, line).on_hover_text("click to use this name").clicked() {
                        pick = self.saved_names.get(i).cloned();
                    }
                }
                if let Some(n) = pick {
                    self.name = n;
                }
            });
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Ferryman Keys")
            .with_inner_size([560.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Ferryman Keys",
        options,
        Box::new(|_cc| Ok(Box::new(App::new()))),
    )
}
