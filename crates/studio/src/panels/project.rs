use std::{collections::HashMap, sync::Arc};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Image, ImageFormat, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, Render, SharedString, StyledImage as _, StatefulInteractiveElement, Styled,
    Subscription, Window, div, img, px,
};
use gpui_base::{
    Button,
    input::{Input, InputBase, InputEvent, InputState},
};
use studio_shell::{
    menu::ContextMenu,
    theme::{colors, radius},
};

use crate::{
    auth,
    cloud::{self, CloudList},
    direct::{self, Direct},
    documents::DocumentManager,
    room::{self, Opening, Rooms, Status, Uploads},
};

struct Renaming {
    id: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct ProjectPanel {
    thumbnails: HashMap<String, (u64, Option<Arc<Image>>)>,
    renaming: Option<Renaming>,
    _observers: Vec<Subscription>,
}

impl ProjectPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            thumbnails: HashMap::new(),
            renaming: None,
            _observers: vec![
                cx.observe_global::<auth::Session>(|_, cx| cx.notify()),
                cx.observe_global::<auth::SignIn>(|_, cx| cx.notify()),
                cx.observe_global::<CloudList>(|this, cx| {
                    this.fetch_thumbnails(cx);
                    cx.notify();
                }),
                cx.observe_global::<Rooms>(|_, cx| cx.notify()),
                cx.observe_global::<Opening>(|_, cx| cx.notify()),
                cx.observe_global::<Uploads>(|_, cx| cx.notify()),
                cx.observe_global::<Direct>(|_, cx| cx.notify()),
                cx.observe_global::<DocumentManager>(|_, cx| cx.notify()),
            ],
        }
    }

    fn fetch_thumbnails(&mut self, cx: &mut Context<Self>) {
        let documents = cx.global::<CloudList>().0.clone();
        for document in documents {
            if document.thumbnail == 0
                || self
                    .thumbnails
                    .get(&document.id)
                    .is_some_and(|(version, _)| *version == document.thumbnail)
            {
                continue;
            }
            let previous = self.thumbnails.get(&document.id).and_then(|(_, image)| image.clone());
            self.thumbnails.insert(document.id.clone(), (document.thumbnail, previous));
            cx.spawn(async move |this, cx| {
                let image = match cloud::thumbnail(cx, &document.id).await {
                    Ok(bytes) => Arc::new(Image::from_bytes(ImageFormat::PNG, bytes)),
                    Err(error) => return eprintln!("썸네일을 받지 못함: {error:#}"),
                };
                let _ = this.update(cx, |this, cx| {
                    if let Some((version, slot)) = this.thumbnails.get_mut(&document.id)
                        && *version == document.thumbnail
                    {
                        *slot = Some(image);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn start_renaming(&mut self, id: String, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_rename(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.renaming = Some(Renaming {
            id,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        let title = renaming.input.read(cx).value().trim().to_owned();
        let unchanged = cx
            .global::<CloudList>()
            .0
            .iter()
            .any(|document| document.id == renaming.id && document.title == title);
        if !title.is_empty() && !unchanged {
            room::rename(renaming.id, title, cx);
        }
        cx.notify();
    }

    fn rename_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let renaming = self.renaming.as_ref()?;
        let input = renaming.input.clone();
        Some(
            row()
                .child(div().child("이름 바꾸기"))
                .child(
                    InputBase::new("project-rename-input")
                        .flex_1()
                        .min_w(px(120.))
                        .h(px(24.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .rounded(radius())
                        .border_1()
                        .border_color(colors().input)
                        .styles(|styles| styles.focused(|style| style.border_color(colors().ring)))
                        .on_mouse_down(MouseButton::Left, {
                            let input = input.clone();
                            move |_, window, cx| input.update(cx, |input, cx| input.focus(window, cx))
                        })
                        .child(Input::new(&input)),
                )
                .child(button("project-rename-save", "저장").on_click(cx.listener(|this, _, _, cx| this.commit_rename(cx))))
                .child(button("project-rename-cancel", "취소").on_click(cx.listener(|this, _, _, cx| {
                    this.renaming = None;
                    cx.notify();
                })))
                .into_any_element(),
        )
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        auth::sign_out(cx);
        cx.set_global(CloudList::default());
        cx.notify();
    }

    fn account(&self, cx: &mut Context<Self>) -> AnyElement {
        let signed_in = cx.has_global::<auth::Session>();
        let state = cx.global::<auth::SignIn>();
        let error = state.error.clone();
        let label = if signed_in {
            "로그인됨"
        } else if state.pending() {
            "로그인 중…"
        } else {
            "로그인 안 됨"
        };
        row()
            .child(div().flex_1().child(label))
            .child(if signed_in {
                button("project-sign-out", "로그아웃")
                    .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx)))
            } else {
                button("project-sign-in", "로그인")
                    .on_click(|_, _, cx| auth::begin_sign_in(cx))
            })
            .when_some(error, |this, error| {
                this.child(div().w_full().text_color(colors().destructive).child(error))
            })
            .into_any_element()
    }

    fn direct(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = direct::on(cx);
        row()
            .child(div().flex_1().child(if on { "실시간 꺼짐: 서버에 직접 주고받기" } else { "실시간 켜짐" }))
            .child(
                button("project-direct-toggle", if on { "실시간 다시 켜기" } else { "실시간 끄기" })
                    .on_click(cx.listener(move |_, _, _, cx| direct::set(!on, cx))),
            )
            .into_any_element()
    }

    fn cloud(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = cx.global::<DocumentManager>().active();
        let status = active.as_ref().and_then(|document| room::status(document, cx));
        let stalled = active.as_ref().and_then(|document| direct::stalled(document, cx));
        let status = match status {
            Some(_) if direct::on(cx) => "실시간 꺼짐, 직접 주고받는 중",
            Some(Status::Connected) => "연결됨",
            Some(Status::Loading) => "앞 기록 불러오는 중",
            Some(Status::Reconnecting) => "다시 연결 중",
            Some(Status::Replaced) => "다른 연결이 대신함",
            Some(Status::Stopped) => "연결 멈춤",
            None => "로컬 문서",
        };
        let job = active.as_ref().and_then(|document| room::upload_job(document, cx));
        let progress = job.as_ref().map(|job| {
            if job.running && job.total > 0 && job.done == job.total {
                "올리는 중: 마무리".to_owned()
            } else if job.running && job.total > 0 {
                format!("올리는 중: 타일 {}/{} ({}%)", job.done, job.total, job.done * 100 / job.total)
            } else if job.running {
                "올리는 중: 준비".to_owned()
            } else {
                format!("올리다 멈춤 (타일 {}/{})", job.done, job.total)
            }
        });
        let failed = job.as_ref().and_then(|job| job.error.clone());
        let upload_label = if job.as_ref().is_some_and(|job| job.id.is_some() && !job.running) {
            "이어서 올리기"
        } else {
            "현재 문서 올리기"
        };
        let opening = cx.global::<Opening>().0.clone();
        let documents = cx.global::<CloudList>().0.clone();
        let rename_row = self.rename_row(cx);
        let panel = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(row().child(div().flex_1().child(format!("현재 문서: {status}"))))
            .when_some(stalled, |this, stalled| {
                this.child(div().w_full().text_color(colors().destructive).child(stalled))
            })
            .child(
                row()
                    .child(
                        button("project-upload", upload_label).on_click(cx.listener(|_, _, _, cx| {
                            if let Some(document) = cx.global::<DocumentManager>().active() {
                                room::upload(&document, cx);
                            }
                        })),
                    )
                    .child(
                        button("project-refresh", "새로고침")
                            .on_click(cx.listener(|_, _, _, cx| crate::file::refresh_cloud(cx))),
                    ),
            )
            .when_some(progress, |this, progress| this.child(row().child(div().flex_1().child(progress))))
            .when_some(failed, |this, failed| {
                this.child(div().w_full().text_color(colors().destructive).child(failed))
            })
            .children(rename_row)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .children(documents.into_iter().enumerate().map(|(index, document)| {
                        let label: SharedString = if opening.contains(&document.id) {
                            "여는 중…".into()
                        } else if !document.complete {
                            format!("{} (올리다 멈춤)", document.title).into()
                        } else {
                            document.title.clone().into()
                        };
                        let source: Option<ImageSource> = self
                            .thumbnails
                            .get(&document.id)
                            .and_then(|(_, image)| image.clone())
                            .map(Into::into);
                        let id = document.id.clone();
                        let complete = document.complete;
                        let tile = div()
                            .id(("project-cloud-document", index))
                            .w(px(76.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.))
                            .p(px(4.))
                            .rounded(radius())
                            .cursor_pointer()
                            .hover(|style| style.bg(colors().accent))
                            .child(thumbnail(source))
                            .child(div().w_full().text_center().truncate().child(label))
                            .when(!complete, |this| {
                                let id = document.id.clone();
                                let title = document.title.clone();
                                this.child(
                                    button_indexed(("project-cloud-discard", index), "지우기").on_click(
                                        move |_, window, cx| {
                                            cx.stop_propagation();
                                            room::discard(id.clone(), title.clone(), window, cx)
                                        },
                                    ),
                                )
                            })
                            .on_click(move |_, _, cx| {
                                if complete {
                                    return room::open(id.clone(), cx);
                                }
                                match room::resumable(&id, cx) {
                                    Some(document) => room::upload(&document, cx),
                                    None => crate::file::report(
                                        "다 올리지 못한 문서입니다. 원래 문서를 열고 '현재 문서 올리기'를 누르면 이어서 올립니다."
                                            .into(),
                                        cx,
                                    ),
                                }
                            });
                        let menu = ContextMenu::new(("project-cloud-menu", index), tile);
                        let menu = if complete {
                            let panel = panel.clone();
                            let id = document.id.clone();
                            let title = document.title.clone();
                            menu.item("이름 바꾸기", move |window, cx| {
                                let (id, title) = (id.clone(), title.clone());
                                panel
                                    .update(cx, |this, cx| this.start_renaming(id, title, window, cx))
                                    .ok();
                            })
                        } else {
                            menu
                        };
                        let id = document.id.clone();
                        let title = document.title.clone();
                        menu.item("지우기", move |window, cx| {
                            if complete {
                                room::remove(id.clone(), title.clone(), window, cx)
                            } else {
                                room::discard(id.clone(), title.clone(), window, cx)
                            }
                        })
                    })),
            )
            .into_any_element()
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let signed_in = cx.has_global::<auth::Session>();
        div()
            .id("project-panel")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .overflow_y_scroll()
            .text_color(colors().foreground)
            .child(
                row()
                    .child(
                        button("project-new", "새 문서")
                            .on_click(|_, _, cx| cx.dispatch_action(&crate::file::NewDocument)),
                    )
                    .child(
                        button("project-open", "열기")
                            .on_click(|_, _, cx| cx.dispatch_action(&crate::file::OpenFile)),
                    ),
            )
            .child(self.account(cx))
            .when(signed_in, |this| this.child(self.direct(cx)).child(self.cloud(cx)))
    }
}

fn thumbnail(source: Option<ImageSource>) -> impl IntoElement {
    div()
        .size(px(64.))
        .rounded(radius())
        .border_1()
        .border_color(colors().input)
        .bg(colors().muted)
        .overflow_hidden()
        .when_some(source, |this, source| {
            this.child(img(source).size_full().object_fit(ObjectFit::Contain))
        })
}

fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn button(id: &'static str, label: &'static str) -> Button {
    button_indexed(id, label)
}

fn button_indexed(id: impl Into<gpui::ElementId>, label: &'static str) -> Button {
    Button::new(id)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(radius())
        .border_1()
        .border_color(colors().input)
        .hover(|style| style.bg(colors().accent))
        .child(label)
}
