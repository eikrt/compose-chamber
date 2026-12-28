//! Mixer: a strip per track with its effect chain, pan, fader and meter, a master
//! strip, and the settings of the selected effect.

use super::App;
use crate::plugins;
use cc_plugins::Param;
use cc_score::{Command, Effect, EffectKind, Id, Instrument, Track};
use eframe::egui::{self, Color32, RichText, Sense, Ui, vec2};

const STRIP_W: f32 = 104.0;
const FADER_H: f32 = 110.0;
/// Width of the settings of a plugin.
const PLUGIN_W: f32 = 380.0;

fn db_text(gain: f32) -> String {
    if gain <= 0.0005 { "-inf dB".to_string() } else { format!("{:+.1} dB", 20.0 * gain.log10()) }
}

/// A vertical meter. `level` is linear; full height is +6 dB, on a square-root scale.
fn meter(ui: &mut Ui, levels: &[f32]) {
    let (rect, _) = ui.allocate_exact_size(vec2(6.0 * levels.len() as f32 + 2.0, FADER_H), Sense::hover());
    let painter = ui.painter();
    for (i, level) in levels.iter().enumerate() {
        let bar = egui::Rect::from_min_size(rect.min + vec2(i as f32 * 6.0, 0.0), vec2(5.0, rect.height()));
        painter.rect_filled(bar, 1.0, Color32::from_gray(34));
        let height = (level / 2.0).clamp(0.0, 1.0).sqrt() * bar.height();
        let color = if *level > 1.0 { Color32::from_rgb(230, 80, 60) } else { Color32::from_rgb(90, 200, 120) };
        painter.rect_filled(bar.with_min_y(bar.bottom() - height), 1.0, color);
    }
}

fn mix(track: Id, gain: Option<f32>, pan: Option<f32>, mute: Option<bool>, solo: Option<bool>) -> Command {
    Command::SetTrack { track, name: None, instrument: None, gain, pan, mute, solo }
}

impl App {
    pub(super) fn mixer(&mut self, ui: &mut Ui) {
        let comp = self.doc.comp().clone();
        // What a strip always shows: name, + Effect, pan, fader and level. The chain
        // gets the rest and scrolls, so a long one cannot push the strip out of the
        // panel: a panel whose contents are taller than it is gets misplaced.
        let spacing = ui.spacing();
        let fixed = 3.0 * spacing.interact_size.y + FADER_H + 6.0 * spacing.item_spacing.y + 28.0;
        let chain_h = (ui.available_height() - fixed).max(spacing.interact_size.y);
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                for (index, track) in comp.tracks().iter().enumerate() {
                    ui.push_id(track.id, |ui| self.strip(ui, index, track, chain_h));
                    ui.separator();
                }
                self.master_strip(ui, comp.master());
                ui.separator();
                self.effect_editor(ui);
            });
        });
    }

    fn strip(&mut self, ui: &mut Ui, index: usize, track: &Track, chain_h: f32) {
        ui.allocate_ui(vec2(STRIP_W, ui.available_height()), |ui| {
            ui.vertical(|ui| {
                ui.set_width(STRIP_W);
                ui.add(egui::Label::new(RichText::new(&track.name).strong()).truncate());

                // The chain, top to bottom in the order the sound passes through.
                egui::ScrollArea::vertical().id_salt("chain").max_height(chain_h).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Instrument::Plugin(plugin) = &track.instrument {
                        let selected = self.effect == Some((track.id, track.id));
                        if ui.selectable_label(selected, RichText::new(&plugin.name).italics()).on_hover_text("Show the instrument's settings").clicked() {
                            self.effect = (!selected).then_some((track.id, track.id));
                        }
                    }
                    for effect in track.effects() {
                        let selected = self.effect == Some((track.id, effect.id));
                        let name = RichText::new(effect.name());
                        let name = if effect.bypass { name.weak().strikethrough() } else { name };
                        if ui.selectable_label(selected, name).on_hover_text("Show this effect's settings").clicked() {
                            self.effect = (!selected).then_some((track.id, effect.id));
                        }
                    }
                });
                ui.menu_button("+ Effect", |ui| {
                    for kind in EffectKind::ALL {
                        if ui.button(kind.name()).clicked() {
                            let id = self.doc.comp().next_id();
                            if self.doc.apply(Command::AddEffect { track: track.id, effect: Effect::new(kind), index: None }) {
                                self.effect = Some((track.id, id));
                            }
                        }
                    }
                    ui.separator();
                    ui.menu_button("Plugin", |ui| {
                        if let Some(plugin) = plugins::menu(ui, self.audio.catalog(), false, None) {
                            let id = self.doc.comp().next_id();
                            if self.doc.apply(Command::AddEffect { track: track.id, effect: Effect::plugin(plugin), index: None }) {
                                self.effect = Some((track.id, id));
                            }
                        }
                    });
                });

                let mut pan = track.pan;
                ui.spacing_mut().slider_width = STRIP_W - 12.0;
                let r = ui.add(egui::Slider::new(&mut pan, -1.0..=1.0).show_value(false)).on_hover_text("Pan (double-click to centre)");
                if r.double_clicked() {
                    self.doc.apply(mix(track.id, None, Some(0.0), None, None));
                } else {
                    self.gesture_edit(&r, mix(track.id, None, Some(pan), None, None));
                }

                ui.horizontal(|ui| {
                    let mut gain = track.gain;
                    ui.spacing_mut().slider_width = FADER_H;
                    let r = ui.add(egui::Slider::new(&mut gain, 0.0..=2.0).vertical().show_value(false)).on_hover_text("Volume");
                    self.gesture_edit(&r, mix(track.id, Some(gain), None, None, None));
                    meter(ui, &[self.audio.track_level(index)]);
                    ui.vertical(|ui| {
                        let mut mute = track.mute;
                        if ui.toggle_value(&mut mute, "M").on_hover_text("Mute").changed() {
                            self.doc.apply(mix(track.id, None, None, Some(mute), None));
                        }
                        let mut solo = track.solo;
                        if ui.toggle_value(&mut solo, "S").on_hover_text("Solo").changed() {
                            self.doc.apply(mix(track.id, None, None, None, Some(solo)));
                        }
                    });
                });
                ui.label(RichText::new(db_text(track.gain)).weak().small());
            });
        });
    }

    fn master_strip(&mut self, ui: &mut Ui, master: f32) {
        ui.vertical(|ui| {
            ui.set_width(70.0);
            ui.label(RichText::new("Master").strong());
            ui.horizontal(|ui| {
                let mut gain = master;
                ui.spacing_mut().slider_width = FADER_H;
                let r = ui.add(egui::Slider::new(&mut gain, 0.0..=2.0).vertical().show_value(false)).on_hover_text("Master volume");
                self.gesture_edit(&r, Command::SetMaster { gain });
                let (left, right) = self.audio.master_levels();
                meter(ui, &[left, right]);
            });
            ui.label(RichText::new(db_text(master)).weak().small());
        });
    }

    /// Settings of the effect picked in a strip.
    fn effect_editor(&mut self, ui: &mut Ui) {
        let comp = self.doc.comp().clone();
        if let Some((track, plugin)) = self.effect.filter(|(track, slot)| track == slot).and_then(|(id, _)| {
            let track = comp.track(id)?;
            match &track.instrument {
                Instrument::Plugin(plugin) => Some((track, plugin)),
                _ => None,
            }
        }) {
            ui.vertical(|ui| {
                ui.set_width(PLUGIN_W);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&plugin.name).strong());
                    ui.label(RichText::new(format!("plays {}", track.name)).weak());
                    self.editor_button(ui, track.id, &format!("{} · {}", plugin.name, track.name));
                });
                self.plugin_params(ui, track.id);
            });
            return;
        }
        let found = self.effect.and_then(|(track, effect)| {
            let track = comp.track(track)?;
            let index = track.effects().iter().position(|e| e.id == effect)?;
            Some((track, index))
        });
        let Some((track, index)) = found else {
            self.effect = None;
            ui.vertical(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new("Pick an effect in a strip to change its settings,\nor add one with + Effect.").weak());
            });
            return;
        };
        let effect = &track.effects()[index];
        let (track_id, id) = (track.id, effect.id);
        ui.vertical(|ui| {
            ui.set_width(if effect.plugin.is_some() { PLUGIN_W } else { 300.0 });
            ui.horizontal(|ui| {
                ui.label(RichText::new(effect.name()).strong());
                ui.label(RichText::new(format!("on {}", track.name)).weak());
            });
            ui.horizontal(|ui| {
                let mut on = !effect.bypass;
                if ui.checkbox(&mut on, "On").changed() {
                    self.doc.apply(Command::SetEffect { track: track_id, effect: id, bypass: Some(!on), param: None });
                }
                let last = track.effects().len() - 1;
                if ui.add_enabled(index > 0, egui::Button::new("Earlier")).on_hover_text("Move up the chain").clicked() {
                    self.doc.apply(Command::MoveEffect { track: track_id, effect: id, index: index - 1 });
                }
                if ui.add_enabled(index < last, egui::Button::new("Later")).on_hover_text("Move down the chain").clicked() {
                    self.doc.apply(Command::MoveEffect { track: track_id, effect: id, index: index + 1 });
                }
                if ui.button("Remove").clicked() {
                    self.doc.apply(Command::RemoveEffect { track: track_id, effect: id });
                    self.effect = None;
                }
                if effect.plugin.is_some() {
                    self.editor_button(ui, id, &format!("{} · {}", effect.name(), track.name));
                }
            });
            ui.spacing_mut().slider_width = 170.0;
            for (i, spec) in effect.kind.params().iter().enumerate() {
                let mut value = effect.params.get(i).copied().unwrap_or(spec.default);
                let slider = egui::Slider::new(&mut value, spec.min..=spec.max).logarithmic(spec.log).suffix(spec.unit).text(spec.name);
                let r = ui.add(slider);
                if r.double_clicked() {
                    self.doc.apply(Command::SetEffect { track: track_id, effect: id, bypass: None, param: Some((i, spec.default)) });
                } else {
                    self.gesture_edit(&r, Command::SetEffect { track: track_id, effect: id, bypass: None, param: Some((i, value)) });
                }
            }
            if effect.plugin.is_some() {
                self.plugin_params(ui, id);
            }
        });
    }

    /// Opens and closes the plugin's own window.
    fn editor_button(&mut self, ui: &mut Ui, slot: Id, title: &str) {
        let mut open = self.audio.editor_open(slot);
        if ui.toggle_value(&mut open, "Window").on_hover_text("The plugin's own window").changed() {
            if !open {
                self.audio.close_editor(slot);
            } else if let Err(e) = self.audio.open_editor(slot, title) {
                self.status = format!("{title}: {e:#}");
            }
        }
    }

    /// The settings of the plugin at a place in the piece, as the plugin lists them.
    /// They are the plugin's to keep: changes go straight to it and are saved with
    /// the project, but are not steps that can be undone.
    fn plugin_params(&mut self, ui: &mut Ui, slot: Id) {
        let Some(plugin) = self.audio.plugin(slot) else {
            ui.label(RichText::new("The plugin is not running.").weak());
            return;
        };
        if plugin.params().is_empty() {
            ui.label(RichText::new("The plugin has no settings to show.").weak());
            return;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Find").weak());
            ui.add(egui::TextEdit::singleline(&mut self.param_filter).desired_width(150.0));
        });
        let needle = self.param_filter.trim().to_lowercase();
        let shown: Vec<&Param> = plugin.params().iter().filter(|p| needle.is_empty() || p.name.to_lowercase().contains(&needle)).collect();
        let row = ui.spacing().interact_size.y;
        ui.spacing_mut().slider_width = 110.0;
        egui::ScrollArea::vertical().id_salt(("plugin-params", slot)).auto_shrink(false).show_rows(ui, row, shown.len(), |ui, rows| {
            for param in &shown[rows] {
                ui.horizontal(|ui| {
                    let mut value = plugin.param(param.id);
                    let mut slider = egui::Slider::new(&mut value, 0.0..=1.0).show_value(false);
                    if param.steps > 0 {
                        slider = slider.step_by(1.0 / param.steps as f64);
                    }
                    let r = ui.add(slider).on_hover_text("Double-click for the plugin's own value");
                    if r.double_clicked() {
                        plugin.set_param(param.id, param.default);
                    } else if r.changed() {
                        plugin.set_param(param.id, value);
                    }
                    let text = format!("{} {}", plugin.param_text(param.id, value), param.units);
                    ui.add_sized([70.0, row], egui::Label::new(RichText::new(text.trim()).weak()).truncate());
                    ui.add(egui::Label::new(&param.name).truncate());
                });
            }
        });
    }
}
