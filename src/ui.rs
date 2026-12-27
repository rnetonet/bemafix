//! Janela do programa: um botão, a barra de progresso, os passos e os resultados.

use gpui::{
    App, Bounds, Context, FocusHandle, Role, SharedString, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, relative, rgb, size,
};

use crate::{
    repair::{self, Event, Outcome, PrinterResult, STEPS, StepState},
    win32::show_error,
};

const BACKGROUND: u32 = 0xF4F6F8;
const SURFACE: u32 = 0xFFFFFF;
const BORDER: u32 = 0xD5DBE1;
const TEXT: u32 = 0x1B2733;
const MUTED: u32 = 0x5A6876;
const ACCENT: u32 = 0x0B5CAD;
const ACCENT_HOVER: u32 = 0x094B8D;
const SUCCESS: u32 = 0x1D7A46;
const DANGER: u32 = 0xB3261E;

pub fn run() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(680.), px(720.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("BemaFix".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, |window, cx| {
            let view = cx.new(BemaFix::new);
            window.focus(&view.read(cx).button_focus.clone(), cx);
            // Depois do UAC, o Windows abriria a janela atrás das outras.
            window.activate_window();
            // Fechar no meio do reparo poderia deixar o Windows com o spooler parado.
            let weak = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                weak.upgrade()
                    .is_none_or(|view| !view.read(cx).is_running())
            });
            view
        });
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                show_error(&format!("Não foi possível abrir a janela: {error}"));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

enum Phase {
    Idle,
    Running,
    Finished(Vec<PrinterResult>),
    Aborted(SharedString),
}

struct BemaFix {
    button_focus: FocusHandle,
    phase: Phase,
    progress: f32,
    steps: [(StepState, SharedString); STEPS.len()],
}

impl BemaFix {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            button_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            phase: Phase::Idle,
            progress: 0.,
            steps: pending_steps(),
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running)
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.phase = Phase::Running;
        self.progress = 0.;
        self.steps = pending_steps();
        cx.notify();

        let (sender, receiver) = async_channel::unbounded();
        std::thread::spawn(move || {
            repair::run(&|event| {
                let _ = sender.send_blocking(event);
            })
        });
        cx.spawn(async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                if this.update(cx, |this, cx| this.handle(event, cx)).is_err() {
                    return;
                }
            }
            // O canal fechou: se não houve evento final, a thread caiu.
            let _ = this.update(cx, |this, cx| {
                if this.is_running() {
                    this.handle(
                        Event::Aborted("O reparo parou por um erro interno.".into()),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn handle(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Step {
                step,
                state,
                detail,
            } => self.steps[step as usize] = (state, detail.into()),
            Event::Progress(progress) => self.progress = progress,
            Event::Finished(results) => self.phase = Phase::Finished(results),
            Event::Aborted(message) => self.phase = Phase::Aborted(message.into()),
        }
        cx.notify();
    }

    fn button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.is_running();
        let label = match &self.phase {
            Phase::Idle => "Corrigir impressoras",
            Phase::Running => "Corrigindo...",
            Phase::Finished(_) | Phase::Aborted(_) => "Testar novamente",
        };
        div()
            .id("start")
            .role(Role::Button)
            .aria_label(label)
            .track_focus(&self.button_focus)
            .flex()
            .justify_center()
            .px_5()
            .py_3()
            .rounded_md()
            .border_2()
            .border_color(rgb(BACKGROUND))
            .bg(rgb(if running { MUTED } else { ACCENT }))
            .text_color(rgb(SURFACE))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .focus_visible(|style| style.border_color(rgb(TEXT)))
            .when(!running, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
            })
            .child(label)
    }

    fn progress_bar(&self) -> impl IntoElement {
        let aborted = matches!(self.phase, Phase::Aborted(_));
        let percent = (self.progress * 100.).round();
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id("progress")
                    .role(Role::ProgressIndicator)
                    .aria_label("Andamento do reparo")
                    .aria_numeric_value(percent as f64)
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .flex_1()
                    .h(px(10.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(rgb(BORDER))
                    .child(
                        div()
                            .h_full()
                            .w(relative(self.progress))
                            .rounded_full()
                            .bg(rgb(if aborted { DANGER } else { ACCENT })),
                    ),
            )
            .child(
                div()
                    .w(px(44.))
                    .text_sm()
                    .text_right()
                    .text_color(rgb(MUTED))
                    .child(format!("{percent}%")),
            )
    }

    fn step_list(&self) -> impl IntoElement {
        card()
            .py_2()
            .children(STEPS.iter().zip(&self.steps).enumerate().map(
                |(index, (title, (state, detail)))| {
                    let number = (index + 1).to_string();
                    let (mark, color) = match state {
                        StepState::Pending => (number, MUTED),
                        StepState::Running => (number, ACCENT),
                        StepState::Done => ("✓".into(), SUCCESS),
                        StepState::Failed => ("✕".into(), DANGER),
                    };
                    let active = *state != StepState::Pending;
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_1()
                        .child(
                            div()
                                .w(px(16.))
                                .flex_none()
                                .text_color(rgb(color))
                                .child(mark),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(rgb(if active { TEXT } else { MUTED }))
                                .when(*state == StepState::Running, |title| {
                                    title.font_weight(gpui::FontWeight::SEMIBOLD)
                                })
                                .child(*title),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(detail.clone()),
                        )
                },
            ))
    }

    fn outcome(&self) -> impl IntoElement {
        let section = div().flex().flex_col().gap_3();
        match &self.phase {
            Phase::Idle | Phase::Running => section,
            Phase::Aborted(message) => section.child(
                card()
                    .p_4()
                    .border_color(rgb(DANGER))
                    .text_color(rgb(DANGER))
                    .child(message.clone()),
            ),
            Phase::Finished(results) => section.children(results.iter().map(result_card)).child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(closing_message(results)),
            ),
        }
    }
}

impl Render for BemaFix {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("root")
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_6()
                    .child(
                        div()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Reparo de impressoras Bematech"),
                            )
                            .child(div().text_sm().text_color(rgb(MUTED)).child(
                                "Os trabalhos pendentes nas filas Bematech serão apagados. O \
                                 reinício do spooler interrompe por instantes todas as impressoras.",
                            )),
                    )
                    .child(self.button(cx))
                    .child(self.progress_bar())
                    .child(self.step_list())
                    .child(self.outcome()),
            )
    }
}

fn pending_steps() -> [(StepState, SharedString); STEPS.len()] {
    std::array::from_fn(|_| (StepState::Pending, SharedString::default()))
}

fn card() -> gpui::Div {
    div()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(SURFACE))
}

fn result_card(result: &PrinterResult) -> impl IntoElement {
    let (label, color) = match result.outcome {
        Outcome::Ok => ("OK", SUCCESS),
        Outcome::Fixed => ("Corrigida", SUCCESS),
        Outcome::Problem => ("Atenção", DANGER),
    };
    card()
        .flex()
        .flex_col()
        .gap_1()
        .p_4()
        .child(
            div()
                .flex()
                .justify_between()
                .gap_3()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(div().min_w_0().truncate().child(result.name.clone()))
                .child(div().flex_none().text_color(rgb(color)).child(label)),
        )
        .child(result.summary.clone())
        .when(!result.notes.is_empty(), |card| {
            card.child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(format!("Avisos: {}.", result.notes.join("; "))),
            )
        })
}

fn closing_message(results: &[PrinterResult]) -> &'static str {
    if results
        .iter()
        .any(|result| result.outcome == Outcome::Problem)
    {
        "Resolva os itens marcados com Atenção e clique em \"Testar novamente\"."
    } else {
        "Pronto. Imprima algo pelo seu sistema para testar novamente."
    }
}
