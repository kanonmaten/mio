//! Kom igång: a guide that sets up Mio on a new computer, one step at a time. Each step reads as
//! done from the status, so the guide starts at the first step that is not, and every step can be
//! run again.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::stepper::{Stepper, StepperItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mio_control_core::command::{Command, Unit};
use mio_control_core::platform;
use mio_control_core::setup::{Step, current};
use mio_control_core::status::Overview;
use mio_control_core::updates::{Part, built_from, script};

use crate::ai::AiPage;
use crate::model::StatusModel;
use crate::operation;
use crate::parts::page_header;
use crate::updates::UpdateBackend;

const GATEWAY_PORT: u16 = 8_787;

/// Asks the shell to open Tailscale och parning with the code showing.
pub struct OpenPairing;

pub struct SetupPage {
    status: Entity<StatusModel>,
    /// The step the user clicked; otherwise the first one not done.
    chosen: Option<Step>,
    chosen_was_open: bool,
    /// "Ställ in serve" is running.
    serving: bool,
    /// The AI page's editor for the AI step: the same view, so what is chosen here can be
    /// changed under AI later.
    ai: Entity<AiPage>,
    _observe: Subscription,
}

impl EventEmitter<OpenPairing> for SetupPage {}

impl SetupPage {
    pub fn new(status: Entity<StatusModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&status, |this: &mut Self, status, cx| {
            // A chosen step that has just become done lets the guide move on; one that was already
            // done when it was chosen stays, so it can be run again.
            if this.chosen_was_open && this.chosen.is_some_and(|step| step.done(status.read(cx).overview(), GATEWAY_PORT)) {
                this.chosen = None;
                this.chosen_was_open = false;
            }
            cx.notify();
        });
        let ai = cx.new(|cx| AiPage::embedded(status.clone(), window, cx));
        Self { status, chosen: None, chosen_was_open: false, serving: false, ai, _observe: observe }
    }

    /// The AI step's editor, so the shell can keep it and the AI page in step.
    pub fn ai(&self) -> &Entity<AiPage> {
        &self.ai
    }

    fn install(&self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        let backend = cx.try_global::<UpdateBackend>().cloned().unwrap_or_else(UpdateBackend::system);
        let text = script(&built_from(), &[part], (backend.autostart)());
        window.push_notification(match (backend.open_terminal)(text) {
            Ok(()) => Notification::info("Installationen körs i terminalen. Guiden går vidare när statusen visar att steget är klart."),
            Err(message) => Notification::error(message),
        }, cx);
    }

    fn action(&self, step: Step, cx: &mut Context<Self>) -> AnyElement {
        // On Windows the user runs the two installers, since the gateway's needs an elevated window.
        let by_hand = match step {
            Step::Gateway => platform::install_by_hand(Unit::Gateway),
            Step::Pianissimo => platform::install_by_hand(Unit::Transcription),
            _ => None,
        };
        if let Some(text) = by_hand {
            let theme = cx.theme().clone();
            return div().id("install-by-hand").test_support().aria_label(text).text_sm().text_color(theme.muted_foreground)
                .child(text)
                .into_any_element();
        }
        let id = SharedString::from(format!("run-{}", Step::ALL.iter().position(|each| *each == step).unwrap_or(0)));
        let button = Button::new(id).primary();
        let element = match step {
            Step::Tools => button.label("Kontrollera igen").icon(IconName::RefreshCw)
                .loading(self.status.read(cx).refreshing()).disabled(self.status.read(cx).refreshing())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.status.update(cx, |status, cx| status.request_refresh(cx));
                })),
            Step::Gateway => button.label("Installera gatewayen i terminalen").on_click(cx.listener(|this, _, window, cx| this.install(Part::Gateway, window, cx))),
            // The step's own controls are the AI editor below; this only reads the status again.
            Step::Ai => button.label("Kontrollera igen").icon(IconName::RefreshCw).outline()
                .loading(self.status.read(cx).refreshing()).disabled(self.status.read(cx).refreshing())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.status.update(cx, |status, cx| status.request_refresh(cx));
                })),
            Step::Pianissimo => button.label("Installera Pianissimo i terminalen").on_click(cx.listener(|this, _, window, cx| this.install(Part::Pianissimo, window, cx))),
            Step::Serve => button.label("Ställ in serve").loading(self.serving).disabled(self.serving).on_click(cx.listener(|this, _, window, cx| {
                this.serving = true;
                cx.notify();
                let task = operation::run(Command::SetupServe, None, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.serving = false;
                        window.push_notification(match result {
                            Ok(_) => Notification::success("Tailscale serve är inställt."),
                            Err(error) => Notification::error(error.to_string()),
                        }, cx);
                        this.status.update(cx, |status, cx| status.request_refresh(cx));
                        cx.notify();
                    });
                })
                .detach();
            })),
            Step::Pair => button.label("Visa parningskod").icon(IconName::Eye).on_click(cx.listener(|_, _, _, cx| cx.emit(OpenPairing))),
        };
        element.into_any_element()
    }
}

fn explain(step: Step, overview: &Overview) -> Vec<String> {
    let yes_no = |done: bool, yes: &str, no: &str| if done { yes.to_owned() } else { no.to_owned() };
    match step {
        Step::Tools => vec![
            match &overview.gpu {
                Some(gpu) => format!("NVIDIA: {} svarar.", gpu.name),
                None => format!("NVIDIA: nvidia-smi svarar inte. {}", platform::hints().gpu_driver),
            },
            "Rust: finns, panelen är byggd med det.".into(),
            match &overview.tailscale {
                Some(tailscale) if tailscale.logged_in => "Tailscale: inloggat.".into(),
                Some(tailscale) if tailscale.installed => format!("Tailscale: inte inloggat. {}", platform::hints().tailscale_login),
                _ => format!("Tailscale: saknas. {}", platform::hints().tailscale_missing),
            },
        ],
        Step::Gateway => vec![
            "Installationen bygger gatewayen i terminalen. Leverantör, nyckel och modell väljer du i nästa steg.".into(),
            yes_no(overview.gateway_health == Some(true), "Gatewayen svarar.", "Gatewayen svarar inte än."),
        ],
        Step::Ai => {
            let tasks = overview.gateway.as_ref().map(|gateway| gateway.tasks.clone()).unwrap_or_default();
            let waiting: Vec<&str> = mio_control_core::ai_settings::TASKS
                .iter()
                .filter(|(task, _)| !tasks.iter().any(|status| status.task == *task && status.configured == Some(true)))
                .map(|(_, label)| *label)
                .collect();
            vec![
                "Lägg till en nyckel för en leverantör, välj modell för Frågor, Vardag och Lektioner, tryck Prova där det behövs och spara. Allt går att ändra senare under AI.".into(),
                match (overview.gateway.is_some(), waiting.is_empty()) {
                    (false, _) => "Gatewayen svarar inte, så det syns inte om AI är klar.".into(),
                    (true, true) => "Alla uppgifter har en modell och en nyckel.".into(),
                    (true, false) => format!("Saknar modell eller nyckel: {}.", waiting.join(", ")),
                },
            ]
        }
        Step::Pianissimo => vec![
            "Installationen hämtar modellen (cirka 2,5 GB första gången) och väntar tills den är laddad.".into(),
            match &overview.pianissimo {
                Some(health) => format!("Pianissimo: {}.", health.label().to_lowercase()),
                None => "Pianissimo svarar inte än.".into(),
            },
        ],
        Step::Serve => vec!["Tailscale skickar port 443 till Pianissimo och 8443 till gatewayen, bara inom ditt tailnet. Funnel slås aldrig på.".into()],
        Step::Pair => vec!["Skanna koden i Mio på telefonen under Inställningar → Parning.".into()],
    }
}

impl Render for SetupPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let overview = self.status.read(cx).overview().clone();
        let first_open = current(&overview, GATEWAY_PORT);
        let step = self.chosen.unwrap_or(first_open);
        let index = Step::ALL.iter().position(|each| *each == step).unwrap_or(0);
        let items = Step::ALL.map(|each| {
            let done = each.done(&overview, GATEWAY_PORT);
            StepperItem::new().icon(if done { IconName::CircleCheck } else { IconName::Info }).child(each.title())
        });
        let done = step.done(&overview, GATEWAY_PORT);
        let state: SharedString = format!("{}: {}", step.title(), if done { "klart" } else { "inte klart" }).into();
        v_flex().id("setup").size_full().overflow_y_scrollbar().p_4().gap_4()
            .child(page_header("Kom igång", "Sätter upp Mio på en ny dator. Steg som redan är klara hoppas över, men alla går att köra igen.", cx))
            .child(Stepper::new("setup-steps").items(items).selected_index(index)
                .on_click(cx.listener(|this, index: &usize, _, cx| {
                    this.chosen = Step::ALL.get(*index).copied();
                    this.chosen_was_open = this.chosen.is_some_and(|step| !step.done(this.status.read(cx).overview(), GATEWAY_PORT));
                    cx.notify();
                })))
            .child(v_flex().id("setup-step").test_support().aria_label(state.clone()).gap_2().p_4().rounded(theme.radius).border_1().border_color(theme.border)
                .child(h_flex().gap_2().child(Icon::new(if done { IconName::CircleCheck } else { IconName::Info })
                    .text_color(if done { theme.success } else { theme.muted_foreground })).child(div().text_lg().child(step.title())))
                .children(explain(step, &overview).into_iter().map(|line| div().text_sm().child(line)))
                .when(step == Step::Ai, |card| card.child(div().pt_2().child(self.ai.clone())))
                .child(h_flex().pt_2().child(self.action(step, cx))))
    }
}
