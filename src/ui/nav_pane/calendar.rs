//! Compact mini month calendar grid rendered in the Calendar sidebar tab.

use std::collections::HashSet;

use chrono::{Datelike, Duration, Local, NaiveDate};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::ui::{
    app::{AppState, CalendarRangeFilter, UiState},
    hitmap::{HitMap, HitTarget},
};

use super::render::truncate;

pub(super) fn draw_mini_calendar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let today = Local::now().date_naive();
    let month_anchor = ui.cal_month_cursor;
    let year = month_anchor.year();
    let month = month_anchor.month();

    let header_title = format!("  {} {year}", month_name(month));
    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate(&header_title, area.width as usize),
            theme.accent_style().add_modifier(Modifier::BOLD),
        )),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if area.height < 2 {
        return;
    }

    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate("  Mo Tu We Th Fr Sa Su", area.width as usize),
            theme.muted_style(),
        )),
        Rect::new(area.x, area.y + 1, area.width, 1),
    );

    let event_days: HashSet<NaiveDate> = app
        .calendar_events
        .iter()
        .filter(|e| !e.is_cancelled)
        .filter_map(crate::models::event_local_date)
        .collect();

    let first_of_month = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today);
    let offset_mon = first_of_month.weekday().num_days_from_monday() as i64;
    let grid_start = first_of_month - Duration::days(offset_mon);

    let selected_date = match ui.cal_range {
        CalendarRangeFilter::SpecificDate(d) => Some(d),
        CalendarRangeFilter::Today => Some(today),
        CalendarRangeFilter::Tomorrow => Some(today + Duration::days(1)),
        _ => None,
    };

    for week in 0..6u16 {
        let y = area.y + 2 + week;
        if y >= area.bottom() {
            break;
        }
        let mut spans = vec![Span::raw(" ")];
        for dow in 0..7i64 {
            let day_date = grid_start + Duration::days((week as i64) * 7 + dow);
            let in_month = day_date.month() == month;
            let is_today = day_date == today;
            let is_sel = selected_date == Some(day_date);
            let has_event = event_days.contains(&day_date);

            let num = format!("{:2}", day_date.day());
            let marker = if has_event { "•" } else { " " };
            let cell_text = format!("{num}{marker}");

            let style = if is_sel {
                theme.nav_selection()
            } else if is_today {
                if theme.no_color {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                }
            } else if !in_month {
                theme.subtle_style()
            } else if has_event {
                Style::default()
                    .fg(theme.accent_soft)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg_primary)
            };

            let cell_x = area.x + 1 + (dow as u16) * 3;
            if cell_x + 3 <= area.right() {
                hitmap.add_line(
                    cell_x,
                    y,
                    3,
                    HitTarget::MiniCalDay {
                        year: day_date.year(),
                        month: day_date.month(),
                        day: day_date.day(),
                    },
                );
            }
            spans.push(Span::styled(cell_text, style));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
}

fn month_name(m: u32) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}
