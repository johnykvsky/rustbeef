//! The playlist table. Only the rows in sight are drawn, so its length does not matter.

use egui::{Align2, CursorIcon, FontId, Rect, Role, ScrollArea, Sense, Ui, WidgetInfo};
use egui::{pos2, vec2};
use egui_phosphor::fill;
use egui_phosphor::regular as icon;
use rustbeef_core::{Column, Item, Playlist};

use crate::selection::Selection;
use crate::theme::{bold, filled, icons, palette};
use crate::widgets::{text, time};

pub const ROW: f32 = 31.0;
const HEADER: f32 = 32.0;
/// Left of the titles, for the mark of the playing track.
const MARK: f32 = 46.0;
const LENGTH: f32 = 84.0;
const NARROWEST: f32 = 60.0;
const HEADINGS: [(Column, &str); 4] = [
    (Column::Title, "Title"),
    (Column::Artist, "Artist"),
    (Column::Album, "Album"),
    (Column::Length, "Length"),
];

pub struct Table<'a> {
    pub playlist: &'a Playlist,
    /// Indexes in the playlist.
    pub rows: &'a [usize],
    pub ids: &'a [u64],
    pub selection: &'a mut Selection,
    pub playing: Option<u64>,
    pub sorted: Option<(Column, bool)>,
    /// Scroll to this one.
    pub reveal: Option<u64>,
    pub can_move: bool,
    /// The selected rows are being dragged. Kept from frame to frame.
    pub moving: &'a mut bool,
}

#[derive(Default)]
pub struct Clicked {
    pub play: Option<u64>,
    /// The selected ones, after the current track.
    pub play_next: bool,
    pub sort: Option<Column>,
    pub remove: bool,
    pub open_folder: Option<u64>,
    /// The playing track is in sight.
    pub playing_seen: bool,
    pub rows_per_page: usize,
    /// Move the selected ones before this one.
    pub move_to: Option<usize>,
}

impl Table<'_> {
    pub fn show(mut self, ui: &mut Ui) -> Clicked {
        let mut clicked = Clicked::default();
        let area = ui.available_rect_before_wrap();
        let (header, body) = area.split_top_bottom_at_y(area.top() + HEADER);
        let columns = columns(ui, area);
        self.header(ui, header, &columns, &mut clicked);
        clicked.rows_per_page = (body.height() / ROW) as usize;

        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
        ScrollArea::vertical()
            .auto_shrink(false)
            .content_margin(0.0)
            .show_viewport(&mut ui, |ui, view| {
                let top = ui.min_rect().top();
                let row_at = |i: usize| {
                    let y = top + i as f32 * ROW;
                    Rect::from_x_y_ranges(area.x_range(), y..=y + ROW)
                };
                ui.set_height(self.rows.len() as f32 * ROW);
                if let Some(id) = self.reveal
                    && let Some(i) = self.ids.iter().position(|row| *row == id)
                {
                    ui.scroll_to_rect_animation(
                        row_at(i),
                        None,
                        egui::style::ScrollAnimation::none(),
                    );
                }
                let first = (view.top() / ROW).max(0.0) as usize;
                let last = ((view.bottom() / ROW).ceil().max(0.0) as usize).min(self.rows.len());
                for i in first..last {
                    let item = &self.playlist.items()[self.rows[i]];
                    if self.playing == Some(item.id) {
                        clicked.playing_seen = true;
                    }
                    self.row(ui, row_at(i), item, &columns, &mut clicked);
                }
                if *self.moving {
                    self.drag(ui, body, top, &mut clicked);
                }
            });
        clicked
    }

    /// Shows where the dragged rows would go. The dragged row itself can be out of sight.
    fn drag(&mut self, ui: &Ui, body: Rect, top: f32, clicked: &mut Clicked) {
        let (pointer, down, dt) = ui.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.primary_down(),
                i.stable_dt.min(0.1),
            )
        });
        let to = pointer
            .filter(|at| body.expand(ROW).contains(*at))
            .map(|at| {
                let line = ((at.y.clamp(body.top(), body.bottom()) - top) / ROW).round();
                (line.max(0.0) as usize).min(self.rows.len())
            });
        if !down {
            *self.moving = false;
            clicked.move_to = to;
            return;
        }
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        if let (Some(to), Some(at)) = (to, pointer) {
            let y = (top + to as f32 * ROW).clamp(body.top() + 1.0, body.bottom() - 1.0);
            ui.painter()
                .hline(body.x_range(), y, (2.0, palette(ui).accent));
            // Near an edge, the list moves on.
            let over =
                (at.y - (body.bottom() - ROW)).max(0.0) + (at.y - (body.top() + ROW)).min(0.0);
            if over != 0.0 {
                ui.scroll_with_delta_animation(
                    vec2(0.0, -over * 25.0 * dt),
                    egui::style::ScrollAnimation::none(),
                );
                ui.ctx().request_repaint();
            }
        }
    }

    fn header(&self, ui: &mut Ui, rect: Rect, columns: &[Rect; 4], clicked: &mut Clicked) {
        let p = palette(ui);
        ui.painter().rect_filled(rect, 0.0, p.panel);
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 0.5, (1.0, p.line));
        for (i, (column, name)) in HEADINGS.into_iter().enumerate() {
            let cell = Rect::from_x_y_ranges(columns[i].x_range(), rect.y_range());
            let response = ui.interact(cell, ui.scope_id().with(name), Sense::click());
            response
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Sort by {name}")));
            let color = if response.hovered() { p.text } else { p.weak };
            let arrow = match self.sorted {
                Some((sorted, descending)) if sorted == column => {
                    if descending {
                        icon::CARET_DOWN
                    } else {
                        icon::CARET_UP
                    }
                }
                _ => "",
            };
            let align = if column == Column::Length {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            let font = FontId::proportional(14.0);
            let width = text(ui, cell, align, name, font, color);
            let x = if column == Column::Length {
                cell.right() - width - 10.0
            } else {
                cell.left() + width + 10.0
            };
            let at = pos2(x, cell.center().y);
            ui.painter()
                .text(at, Align2::CENTER_CENTER, arrow, icons(12.0), color);
            if response.clicked() {
                clicked.sort = Some(column);
            }
        }
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        item: &Item,
        columns: &[Rect; 4],
        clicked: &mut Clicked,
    ) {
        let p = palette(ui);
        let response = ui.interact(rect, ui.scope_id().with(item.id), Sense::click_and_drag());
        let selected = self.selection.contains(item.id);
        let playing = self.playing == Some(item.id);
        let length = item.duration.map(time).unwrap_or_default();
        response.widget_info(|| {
            let name = format!("{}, {}, {}, {length}", item.title, item.artist, item.album);
            WidgetInfo::selected(Role::ListBoxOption, true, selected, name)
        });

        let fill = if selected {
            Some(p.selected)
        } else if playing {
            Some(p.playing)
        } else {
            response.hovered().then_some(p.hovered)
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, 0.0, fill);
        }
        let color = if item.failed { p.weak } else { p.text };
        let font = if playing {
            bold(14.0)
        } else {
            FontId::proportional(14.0)
        };
        let mark = pos2(rect.left() + 17.0, rect.center().y);
        if playing {
            ui.painter().text(
                mark,
                Align2::CENTER_CENTER,
                fill::PLAY,
                filled(11.0),
                p.accent,
            );
        } else if item.failed {
            ui.painter().text(
                mark,
                Align2::CENTER_CENTER,
                icon::WARNING,
                icons(14.0),
                p.warning,
            );
        }
        for (cell, value) in columns
            .iter()
            .zip([&item.title, &item.artist, &item.album, &length])
        {
            let cell = Rect::from_x_y_ranges(cell.x_range(), rect.y_range());
            let align = if std::ptr::eq(value, &length) {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            text(ui, cell, align, value, font.clone(), color);
        }

        let modifiers = ui.input(|i| i.modifiers);
        if response.double_clicked() {
            clicked.play = Some(item.id);
        } else if response.clicked() {
            self.selection
                .click(item.id, modifiers.command, modifiers.shift, self.ids);
        }
        if response.drag_started_by(egui::PointerButton::Primary) && !modifiers.any() {
            self.selection.right_click(item.id);
            *self.moving = self.can_move;
        }
        if response.secondary_clicked() {
            self.selection.right_click(item.id);
        }
        response.context_menu(|ui| {
            if ui.button("Play").clicked() {
                clicked.play = Some(item.id);
            }
            if ui.button("Play next").clicked() {
                clicked.play_next = true;
            }
            if ui.button("Open folder").clicked() {
                clicked.open_folder = Some(item.id);
            }
            ui.separator();
            if ui.button("Remove from playlist").clicked() {
                clicked.remove = true;
            }
        });
    }
}

/// Where the columns are. Dragging the borders between them changes their share of the width.
fn columns(ui: &mut Ui, area: Rect) -> [Rect; 4] {
    let id = egui::Id::unique("column widths");
    let mut shares = ui
        .data_mut(|d| d.get_persisted::<[f32; 3]>(id))
        .filter(|shares| shares.iter().all(|s| s.is_finite() && *s > 0.0))
        .unwrap_or([1.0; 3]);
    let sum: f32 = shares.iter().sum();
    let left = area.left() + MARK;
    let right = area.right() - LENGTH;
    let width = (right - left).max(1.0);
    shares = shares.map(|share| share / sum * width);

    let mut x = left;
    for i in 0..2 {
        x += shares[i];
        let grip = Rect::from_x_y_ranges(x - 9.0..=x - 1.0, area.top()..=area.top() + HEADER);
        let response = ui.interact(grip, id.with(i), Sense::drag());
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            let line = palette(ui).line;
            // Over the header, which is drawn later.
            ui.ctx()
                .debug_painter()
                .vline(x - 5.0, grip.y_range().shrink(7.0), (2.0, line));
        }
        if response.dragged() {
            let smallest = NARROWEST.min(shares[i]).min(shares[i + 1]);
            let by = response.drag_delta().x;
            let by = by.clamp(smallest - shares[i], shares[i + 1] - smallest);
            shares[i] += by;
            shares[i + 1] -= by;
            x += by;
            ui.data_mut(|d| d.insert_persisted(id, shares));
        }
    }

    let mut x = left;
    let mut cell = |width: f32| {
        let rect = Rect::from_min_size(pos2(x, area.top()), vec2(width - 14.0, ROW));
        x += width;
        rect
    };
    let [title, artist, album] = shares.map(&mut cell);
    let length = Rect::from_x_y_ranges(right..=area.right() - 14.0, area.top()..=area.top() + ROW);
    [title, artist, album, length]
}
