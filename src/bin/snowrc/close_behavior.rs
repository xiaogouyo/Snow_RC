use super::*;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum CloseBehavior {
    #[default]
    Ask,
    Tray,
    Exit,
}

impl CloseBehavior {
    pub(super) const OPTIONS: [(Self, &'static str); 3] = [
        (Self::Ask, "每次询问"),
        (Self::Tray, "后台运行"),
        (Self::Exit, "关闭应用"),
    ];

    pub(super) fn load(folder: &std::path::Path) -> Self {
        fs::read(folder.join("close-behavior.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn save(self, folder: &std::path::Path) -> Result<()> {
        fs::create_dir_all(folder)?;
        let temp = folder.join(format!("close-behavior-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            fs::write(&temp, serde_json::to_vec(&self)?)?;
            fs::rename(&temp, folder.join("close-behavior.json"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

#[derive(Default)]
pub(super) struct ClosePrompt {
    remember: bool,
    error: Option<String>,
}

impl Desktop {
    pub(super) fn save_close_behavior(&mut self, behavior: CloseBehavior) -> Result<()> {
        behavior.save(&data_folder()?)?;
        self.close_behavior = behavior;
        Ok(())
    }

    // Return true if the OS should close the window on this request.
    pub(super) fn allow_main_close(&mut self) -> bool {
        if self.quitting {
            return true;
        }
        let hide = || self.tray.as_ref().is_some_and(tray::Tray::hide);
        if self.unattended {
            // The SCM host owns unattended desktop connections. Closing the
            // management UI must exit it instead of leaving a hidden UI process.
            return true;
        }
        if self.close_prompt.is_some() {
            return false;
        }
        match self.close_behavior {
            CloseBehavior::Exit => return true,
            CloseBehavior::Tray if hide() => return false,
            _ => {}
        }
        self.close_prompt = Some(ClosePrompt::default());
        false
    }

    pub(super) fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.close_prompt.as_mut() else {
            return;
        };
        let can_hide = self.tray.as_ref().is_some_and(tray::Tray::available);
        let mut choice = None;
        let mut cancel = false;
        let modal = egui::Modal::new("main_close_dialog".into())
            .frame(design::modal_frame(24))
            .backdrop_color(design::backdrop(1.0))
            .show(ctx, |ui| {
                ui.set_width(350.0);
                ui.label(RichText::new("关闭 SnowRC？").strong().size(22.0).color(INK));
                ui.add_space(8.0);
                ui.colored_label(MUTED, "后台运行会将主窗口收起到系统托盘。关闭应用会结束当前客户端及其正在进行的连接。");
                if !can_hide {
                    ui.colored_label(MUTED, "系统托盘暂不可用。可以取消并保留主窗口，或关闭应用。");
                }
                if let Some(error) = &prompt.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(12.0);
                ui.checkbox(&mut prompt.remember, "记住我的选择");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if action(ui, can_hide, "后台运行", egui::vec2(100.0, 34.0)).clicked() {
                        choice = Some(CloseBehavior::Tray);
                    }
                    if ui.add_sized([100.0, 34.0], egui::Button::new("关闭应用")).clicked() {
                        choice = Some(CloseBehavior::Exit);
                    }
                    cancel = ui.link("取消").clicked();
                });
            });
        let remember = prompt.remember;
        if cancel || modal.should_close() {
            self.close_prompt = None;
        } else if let Some(choice) = choice {
            if remember && let Err(error) = self.save_close_behavior(choice) {
                self.close_prompt.as_mut().unwrap().error =
                    Some(format!("无法保存关闭偏好：{error}"));
                return;
            }
            if choice == CloseBehavior::Exit {
                self.close_prompt = None;
                self.quit(ctx);
            } else if self.tray.as_ref().is_some_and(tray::Tray::hide) {
                self.close_prompt = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_round_trips_and_invalid_or_missing_settings_ask() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("snowrc-close-{}", uuid::Uuid::new_v4()));
        assert_eq!(CloseBehavior::load(&dir), CloseBehavior::Ask);
        for (choice, _) in CloseBehavior::OPTIONS {
            choice.save(&dir)?;
            assert_eq!(CloseBehavior::load(&dir), choice);
        }
        fs::write(dir.join("close-behavior.json"), b"invalid")?;
        assert_eq!(CloseBehavior::load(&dir), CloseBehavior::Ask);
        fs::remove_file(dir.join("close-behavior.json"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn unattended_close_exits_management_ui_without_a_prompt() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        app.unattended = true;
        for (behavior, _) in CloseBehavior::OPTIONS {
            app.close_behavior = behavior;
            assert!(app.allow_main_close());
            assert!(app.close_prompt.is_none());
            assert!(app.unattended);
        }
    }

    #[test]
    fn attended_close_can_cancel_or_quit_and_recovers_if_tray_is_missing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        app.unattended = false;
        app.close_behavior = CloseBehavior::Ask;
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let mut frame = |close: bool, events: Vec<egui::Event>| {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 680.0),
                )),
                events,
                ..Default::default()
            };
            if close {
                raw.viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .events
                    .push(egui::ViewportEvent::Close);
            }
            let out = ctx.run(raw, |ctx| {
                app.tick_tray(ctx);
                app.close_dialog(ctx);
            });
            (out, app.close_prompt.is_some(), app.quitting)
        };
        let (opened, prompt, quitting) = frame(true, vec![]);
        assert!(prompt && !quitting);
        assert!(
            opened.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::CancelClose)
        );
        frame(false, vec![]);
        let (_, prompt, _) = frame(
            false,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!prompt);
        frame(true, vec![]);
        let (out, _, _) = frame(false, vec![]);
        let exit = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == "关闭应用" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("visible exit button");
        let click = |pressed| {
            vec![
                egui::Event::PointerMoved(exit),
                egui::Event::PointerButton {
                    pos: exit,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        frame(false, click(true));
        let (exit_frame, prompt, quitting) = frame(false, click(false));
        assert!(!prompt && quitting);
        assert!(
            exit_frame.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        let (closing, _, _) = frame(true, vec![]);
        assert!(
            !closing.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::CancelClose)
        );
        assert_eq!(app.close_behavior, CloseBehavior::Ask);
        app.quitting = false;
        app.close_behavior = CloseBehavior::Exit;
        assert!(app.allow_main_close() && app.close_prompt.is_none());
        app.close_behavior = CloseBehavior::Tray;
        assert!(!app.allow_main_close() && app.close_prompt.is_some());
    }
}
