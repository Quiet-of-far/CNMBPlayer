use crate::app::{App, input_controller::HitRect};
use crate::data::config::Language;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    app.clear_settings_item_hits();
    let size = frame.area();
    let qr_width = app.bili_login.qr_text.as_ref().map_or(0, |s| {
        s.lines().map(|l| l.chars().count()).max().unwrap_or(0)
    }) as u16;
    let qr_height = app
        .bili_login
        .qr_text
        .as_ref()
        .map_or(0, |s| s.lines().count()) as u16;
    let width = 70.max(qr_width.saturating_add(4)).min(size.width);
    let height = 16.max(qr_height.saturating_add(9)).min(size.height);
    let area = Rect::new(
        size.x + (size.width - width) / 2,
        size.y + (size.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let zh = app.config.language == Language::Zh;
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(if zh {
                " B站账号 "
            } else {
                " Bilibili account "
            })
            .style(
                Style::default()
                    .fg(app.theme.color_text())
                    .bg(app.theme.color_surface()),
            ),
        area,
    );
    let inner = area.inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });
    if inner.width == 0 || inner.height < 7 {
        return;
    }
    let name = app.bili_account_name();
    let account = match name.as_ref() {
        Some(name) => format!("{}: {}", if zh { "已登录" } else { "Signed in" }, name),
        None => if zh {
            "当前使用游客模式"
        } else {
            "Currently using guest mode"
        }
        .into(),
    };
    frame.render_widget(
        Paragraph::new(account).alignment(Alignment::Center),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let status = Rect::new(inner.x, inner.y + 1, inner.width, 2);
    frame.render_widget(
        Paragraph::new(app.bili_login.status.clone())
            .wrap(Wrap { trim: true })
            .alignment(Alignment::Center),
        status,
    );
    let image_area = Rect::new(
        inner.x,
        inner.y + 3,
        inner.width,
        inner.height.saturating_sub(7),
    );
    if let Some(qr) = &app.bili_login.qr_text {
        let w = qr.lines().map(|s| s.chars().count()).max().unwrap_or(0) as u16;
        let h = qr.lines().count() as u16;
        if w <= image_area.width && h <= image_area.height {
            let rect = Rect::new(
                image_area.x + (image_area.width - w) / 2,
                image_area.y + (image_area.height - h) / 2,
                w,
                h,
            );
            // Use fixed contrast and a quiet zone; QR readability must not depend on theme.
            frame.render_widget(
                Paragraph::new(qr.clone())
                    .style(Style::default().fg(Color::Black).bg(Color::White)),
                rect,
            );
        } else {
            frame.render_widget(
                Paragraph::new(if zh {
                    "请扩大终端窗口以显示完整二维码"
                } else {
                    "Enlarge the terminal to display the complete QR code"
                })
                .wrap(Wrap { trim: true })
                .alignment(Alignment::Center),
                image_area,
            );
        }
    }
    let labels = [
        if zh {
            "扫码登录 / 换号 / 刷新"
        } else {
            "Scan / switch account / refresh"
        },
        if zh {
            "退出B站账号"
        } else {
            "Sign out of Bilibili"
        },
    ];
    for (index, label) in labels.iter().enumerate() {
        let rect = Rect::new(inner.x, inner.bottom() - 3 + index as u16, inner.width, 1);
        let style = if index == 1 && name.is_none() {
            Style::default().fg(app.theme.color_subtext())
        } else if app.bili_login.selected == index {
            Style::default()
                .fg(app.theme.color_accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.theme.color_text())
        };
        frame.render_widget(
            Paragraph::new(format!("[ {label} ]"))
                .style(style)
                .alignment(Alignment::Center),
            rect,
        );
        app.push_settings_item_hit(
            HitRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            },
            index,
        );
    }
    frame.render_widget(
        Paragraph::new(if zh {
            "↑↓ 选择 · Enter 执行 · R 刷新 · Esc 取消/返回"
        } else {
            "↑↓ select · Enter confirm · R refresh · Esc cancel/back"
        })
        .alignment(Alignment::Center)
        .style(Style::default().fg(app.theme.color_subtext())),
        Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
    );
}
