//! Aplicação de temas (dark/light + accent) sobre `egui::Context`.
//!
//! Extraído de `lib.rs` (#40) — métodos de `AranduApp` num `impl` próprio
//! do módulo; o estado continua no tipo central.

use egui::{FontId, Stroke, TextStyle};

use arandu_config::Theme;

use super::AranduApp;
use super::SELECTION_ALPHA;
use super::util::{mix_color, parse_hex_color, with_alpha};

impl AranduApp {
    pub(super) fn apply_theme(&self, ctx: &egui::Context) {
        let theme = &self.theme;
        let egui_theme = if theme.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_theme(egui_theme);

        let mut style = (*ctx.style_of(egui_theme)).clone();
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(12.5));

        // Margem interna uniforme dos modais/`Frame::popup` (8-12pt); sem
        // cores próprias, apenas o espaçamento do tema.
        style.spacing.window_margin = egui::Margin::same(10);

        let mut visuals = if theme.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };

        let color = |value: &Option<String>| value.as_deref().and_then(parse_hex_color);
        let background = color(&theme.background);
        let panel = color(&theme.panel);
        let text = color(&theme.text);
        let text_muted = color(&theme.text_muted);
        let border = color(&theme.border);

        // Fundos: a janela e as barras usam `background`; os painéis, `panel`.
        if let Some(fill) = background.or(panel) {
            visuals.window_fill = fill;
            visuals.faint_bg_color = fill;
        }
        if let Some(fill) = panel.or(background) {
            visuals.panel_fill = fill;
        }

        if let Some(text) = text {
            visuals.override_text_color = Some(text);
            visuals.widgets.noninteractive.fg_stroke.color = text;
            visuals.widgets.inactive.fg_stroke.color = text;
        }
        if let Some(muted) = text_muted {
            visuals.weak_text_color = Some(muted);
        }

        if let Some(accent) = parse_hex_color(&theme.accent) {
            visuals.selection.bg_fill = with_alpha(accent, SELECTION_ALPHA);
            visuals.selection.stroke = Stroke::new(1.0, accent);
            visuals.hyperlink_color = accent;
            visuals.widgets.active.bg_stroke = Stroke::new(1.0, accent);
        }

        if let Some(border) = border {
            let stroke = Stroke::new(1.0, border);
            visuals.widgets.noninteractive.bg_stroke = stroke;
            visuals.window_stroke = stroke;
        }

        // Superfícies de widgets derivadas do fundo com contraste previsível,
        // em vez de reaproveitar os cinzas fixos do egui.
        let base = panel.or(background);
        let towards = text.unwrap_or(visuals.text_color());
        if let Some(base) = base {
            let tint = |amount: f32| mix_color(base, towards, amount);
            visuals.widgets.noninteractive.bg_fill = base;
            visuals.widgets.noninteractive.weak_bg_fill = base;
            visuals.widgets.inactive.bg_fill = tint(0.14);
            visuals.widgets.inactive.weak_bg_fill = tint(0.10);
            visuals.widgets.hovered.bg_fill = tint(0.20);
            visuals.widgets.hovered.weak_bg_fill = tint(0.16);
            visuals.widgets.active.bg_fill = tint(0.28);
            visuals.widgets.active.weak_bg_fill = tint(0.24);
        }

        // O estilo é por tema no egui 0.37; um único ponto de configuração
        // concentra tema + tipografia + paleta.
        style.visuals = visuals;
        ctx.set_style_of(egui_theme, style);
    }

    /// Alterna para o próximo tema disponível e persiste a escolha.
    pub(super) fn cycle_theme(&mut self, ctx: &egui::Context) {
        let available = Theme::available();
        if available.is_empty() {
            return;
        }
        let current = available
            .iter()
            .position(|theme| theme.name == self.config.theme.name)
            .map_or(0, |index| (index + 1) % available.len());
        self.config.theme = available[current].clone();
        self.theme = self.config.theme.clone();
        self.apply_theme(ctx);
        #[cfg(not(test))]
        if let Err(error) = self.config.save() {
            eprintln!("arandu: não foi possível salvar o tema: {error}");
        }
    }
}
