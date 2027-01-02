use std::sync::Arc;

use anyhow::Result;
use db::{AppDatabase, kvp::KeyValueStore};
use fs::Fs;
use gpui::{
    Action, App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, Render, Subscription,
    Task, Window, prelude::*,
};
use project::DisableAiSettings;
use settings::{Settings, SettingsContent, SettingsStore, update_settings_file_with_completion};
use theme_settings::ThemeSettings;
use title_bar::platform_title_bar::TitleBarSettings;
use ui::{ButtonStyle, KeyBinding, prelude::*};
use util::ResultExt;
use workspace::{ModalView, Workspace};

use super::{app_menus, browser, modes, writing};

gpui::actions!(personal, [OpenPersonalSettings]);

const LANGUAGE_KEY: &str = "personal.menu_language.v1";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Language {
    #[default]
    Chinese,
    English,
}

impl gpui::Global for Language {}

impl Language {
    fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("en") => Self::English,
            _ => Self::Chinese,
        }
    }

    fn text(self, chinese: &'static str, english: &'static str) -> &'static str {
        match self {
            Self::Chinese => chinese,
            Self::English => english,
        }
    }

    pub(super) fn translator(self) -> fn(&str) -> Option<&'static str> {
        match self {
            Self::Chinese => app_menus::chinese_label,
            Self::English => app_menus::english_label,
        }
    }

    fn install(self, cx: &mut App) {
        cx.set_global(self);
        cx.set_global(title_bar::ApplicationMenuLabels(self.translator()));
    }
}

pub(super) fn language(cx: &mut App) -> Language {
    if let Some(language) = cx.try_global::<Language>() {
        return *language;
    }
    let Some(db) = cx.try_global::<AppDatabase>() else {
        return Language::default();
    };
    let value = KeyValueStore::from_app_db(db)
        .read_kvp(LANGUAGE_KEY)
        .log_err()
        .flatten();
    let language = Language::from_value(value.as_deref());
    language.install(cx);
    language
}

pub(super) fn open(
    workspace: &mut Workspace,
    _: &OpenPersonalSettings,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.app_state().fs.clone();
    language(cx);
    workspace.toggle_modal(window, cx, |_, cx| Preferences {
        fs,
        focus: cx.focus_handle(),
        saving: false,
        failed: false,
        _settings: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        _language: cx.observe_global::<Language>(|_, cx| cx.notify()),
    });
}

#[derive(Clone, Copy)]
enum Preference {
    MenuBar(bool),
    UiSize(f32),
    EditorSize(f32),
}

impl Preference {
    fn apply(self, settings: &mut SettingsContent) {
        let font_size = |size: f32| f32::from(theme_settings::clamp_font_size(px(size))).into();
        match self {
            Self::MenuBar(show) => {
                settings.title_bar.get_or_insert_default().show_menus = Some(show);
            }
            Self::UiSize(size) => settings.theme.ui_font_size = Some(font_size(size)),
            Self::EditorSize(size) => settings.theme.buffer_font_size = Some(font_size(size)),
        }
    }
}

struct Preferences {
    fs: Arc<dyn Fs>,
    focus: FocusHandle,
    saving: bool,
    failed: bool,
    _settings: Subscription,
    _language: Subscription,
}

impl EventEmitter<DismissEvent> for Preferences {}
impl ModalView for Preferences {}
impl Focusable for Preferences {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Preferences {
    fn track(&mut self, task: Task<Result<()>>, cx: &mut Context<Self>) {
        self.saving = true;
        self.failed = false;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let failed = task.await.log_err().is_none();
            if let Some(view) = view.upgrade() {
                view.update(cx, |this, cx| {
                    this.saving = false;
                    this.failed = failed;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn change_language(&mut self, language: Language, cx: &mut Context<Self>) {
        if self.saving || cx.try_global::<Language>() == Some(&language) {
            return;
        }
        let Some(db) = cx.try_global::<AppDatabase>() else {
            self.failed = true;
            cx.notify();
            return;
        };
        let store = KeyValueStore::from_app_db(db);
        let task = cx.spawn(async move |_, cx| {
            store
                .write_kvp(LANGUAGE_KEY.into(), language.text("zh-CN", "en").into())
                .await?;
            cx.update(|cx| {
                language.install(cx);
                super::reload_menus(cx);
            });
            Ok(())
        });
        self.track(task, cx);
    }

    fn save(&mut self, preference: Preference, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        // The settings store updates only changed JSON paths, preserving comments,
        // unrelated preferences and keys from other versions of the editor.
        let completion =
            update_settings_file_with_completion(self.fs.clone(), cx, move |settings, _| {
                preference.apply(settings);
            });
        let task = cx.spawn(async move |_, _| completion.await?);
        self.track(task, cx);
    }

    fn font_row(
        &self,
        interface: bool,
        label: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let settings = ThemeSettings::get_global(cx);
        let (font, size) = if interface {
            (&settings.ui_font, settings.ui_font_size_settings())
        } else {
            (&settings.buffer_font, settings.buffer_font_size_settings())
        };
        let size = f32::from(size);
        let adjust = |button: &'static str, icon: IconName, delta: f32| {
            IconButton::new((button, usize::from(interface)), icon)
                .disabled(self.saving)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let preference = if interface {
                        Preference::UiSize(size + delta)
                    } else {
                        Preference::EditorSize(size + delta)
                    };
                    this.save(preference, cx);
                }))
        };
        h_flex()
            .gap_2()
            .py_1()
            .child(Label::new(label))
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    Label::new(font.family.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .child(adjust("decrease-size", IconName::Dash, -1.))
            .child(Label::new(format!("{size} px")))
            .child(adjust("increase-size", IconName::Plus, 1.))
    }

    fn launch(
        action: impl Action,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |_, _, window, cx| {
            let action = action.boxed_clone();
            cx.emit(DismissEvent);
            window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
        })
    }

    fn shortcut(label: &'static str, action: impl Action, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .id(label)
            .flex_1()
            .min_w_0()
            .gap_1()
            .py_1p5()
            .px_2()
            .rounded_md()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(Label::new(label).truncate()),
            )
            .child(KeyBinding::for_action(&action, cx).color(Color::Muted))
            .on_click(Self::launch(action, cx))
    }
}

impl Render for Preferences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = cx.try_global::<Language>().copied().unwrap_or_default();
        let text = |zh, en| language.text(zh, en);
        let menus = TitleBarSettings::get_global(cx).show_menus;
        let language_button = |value: Language| {
            let label = value.text("简体中文", "English");
            Button::new(label, label)
                .style(if value == language {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .disabled(self.saving)
                .on_click(cx.listener(move |this, _, _, cx| this.change_language(value, cx)))
        };
        let section = || {
            v_flex()
                .px_4()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().colors().border)
        };
        let show_agent = !DisableAiSettings::get_global(cx).disable_ai;
        v_flex()
            .id("personal-settings")
            .track_focus(&self.focus)
            .key_context("PersonalSettings")
            .w(rems(39.))
            .max_w(window.viewport_size().width * 0.94)
            .max_h(window.viewport_size().height * 0.82)
            .elevation_3(cx)
            .overflow_y_scroll()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                section().child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(IconName::Settings).color(Color::Accent))
                        .child(
                            Label::new(text("个人版设置", "Personal Settings"))
                                .weight(gpui::FontWeight::SEMIBOLD),
                        )
                        .child(
                            Label::new("Zed Personal 1.0")
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        )
                        .child(div().flex_1())
                        .child(KeyBinding::for_action(&OpenPersonalSettings, cx))
                        .child(
                            IconButton::new("close", IconName::Close)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                        ),
                ),
            )
            .child(
                section()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Label::new(text(
                                "菜单和设置中心语言",
                                "Menus and personal settings",
                            )))
                            .child(div().flex_1())
                            .child(language_button(Language::Chinese))
                            .child(language_button(Language::English)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(text("菜单栏", "Menu bar")))
                            .child(
                                Label::new(if menus {
                                    text("常驻显示", "Always visible")
                                } else {
                                    text("收起到菜单图标", "Collapsed")
                                })
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(
                                    "toggle-menus",
                                    if menus {
                                        text("收起", "Collapse")
                                    } else {
                                        text("展开", "Expand")
                                    },
                                )
                                .disabled(self.saving)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.save(Preference::MenuBar(!menus), cx)
                                    },
                                )),
                            ),
                    )
                    .child(self.font_row(true, text("界面字号", "Interface font size"), cx))
                    .child(self.font_row(false, text("编辑器字号", "Editor font size"), cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(text("主题", "Theme")))
                            .child(
                                Label::new(cx.theme().name.clone())
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("select-theme", text("选择主题…", "Choose theme…"))
                                    .on_click(Self::launch(
                                        zed_actions::theme_selector::Toggle::default(),
                                        cx,
                                    )),
                            ),
                    ),
            )
            .child(
                section()
                    .child(
                        Label::new(text("常用功能", "Quick access"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(Self::shortcut(
                                text("工作模式", "Work modes"),
                                modes::SwitchMode,
                                cx,
                            ))
                            .child(Self::shortcut(
                                text("SSH 远程训练", "SSH training"),
                                modes::OpenServers,
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(Self::shortcut(
                                text("论文库", "Paper library"),
                                browser::OpenPaperLibrary,
                                cx,
                            ))
                            .child(Self::shortcut(
                                text("LaTeX 写作", "LaTeX workspace"),
                                writing::OpenWriting,
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(Self::shortcut(
                                text("训练监控", "Training monitor"),
                                agent_ui::training_monitor::Toggle,
                                cx,
                            ))
                            .child(Self::shortcut(
                                text("实验中心", "Experiments"),
                                agent_ui::training_monitor::OpenExperiments,
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(Self::shortcut(
                                text("新建浏览器标签页", "New browser tab"),
                                browser::NewTab,
                                cx,
                            ))
                            .when(show_agent, |row| {
                                row.child(Self::shortcut(
                                    text("AI 对话管理中心", "Conversations"),
                                    agent_ui::OpenConversationCenter::default(),
                                    cx,
                                ))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .child(
                        Label::new(if self.failed {
                            text(
                                "保存失败，请检查设置文件和目录权限。",
                                "Save failed. Check your settings file and permissions.",
                            )
                        } else if self.saving {
                            text("正在保存…", "Saving…")
                        } else {
                            text("更改自动保存到个人版。", "Changes save automatically.")
                        })
                        .color(if self.failed {
                            Color::Error
                        } else {
                            Color::Muted
                        })
                        .size(LabelSize::Small),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("keymap", text("键盘快捷键", "Key bindings"))
                            .on_click(Self::launch(zed_actions::OpenKeymap, cx)),
                    )
                    .child(
                        Button::new("settings", text("全部设置", "All settings"))
                            .style(ButtonStyle::Filled)
                            .on_click(Self::launch(zed_actions::OpenSettings, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_defaults_to_chinese_and_can_be_switched_back() {
        assert!(Language::from_value(None) == Language::Chinese);
        assert!(Language::from_value(Some("en")) == Language::English);
        assert!(Language::from_value(Some("zh-CN")) == Language::Chinese);
    }

    #[test]
    fn resizing_and_menu_visibility_preserve_other_settings() -> Result<()> {
        let mut settings: SettingsContent = serde_json::from_str(
            r#"{"ui_font_size":16,"buffer_font_size":15,"title_bar":{"show_sign_in":false},"auto_update":false}"#,
        )?;
        Preference::EditorSize(19.).apply(&mut settings);
        Preference::MenuBar(true).apply(&mut settings);
        let actual = serde_json::to_value(settings)?;
        assert_eq!(actual["title_bar"]["show_sign_in"], false);
        assert_eq!(actual["title_bar"]["show_menus"], true);
        assert_eq!(actual["auto_update"], false);
        assert_eq!(actual["ui_font_size"].as_f64(), Some(16.));
        assert_eq!(actual["buffer_font_size"].as_f64(), Some(19.));
        Ok(())
    }
}
