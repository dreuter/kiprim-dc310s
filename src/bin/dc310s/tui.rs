use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{Event as TermEvent, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use kiprim_dc310s::{Dc310s, Event, MAX_CURRENT, MAX_VOLTAGE, Mode, Settings, Status};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::interval;

const WINDOW_S: f64 = 60.0;
const MAX_POINTS: usize = 2400;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Voltage,
    Current,
    Ovp,
    Ocp,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Voltage => "Voltage (V)",
            Field::Current => "Current (A)",
            Field::Ovp => "OVP (V)",
            Field::Ocp => "OCP (A)",
        }
    }
}

struct Input {
    field: Field,
    text: String,
}

struct App {
    psu: Dc310s,
    port: String,
    identity: String,
    settings: Option<Settings>,
    status: Option<Status>,
    volts: VecDeque<(f64, f64)>,
    amps: VecDeque<(f64, f64)>,
    start: Instant,
    input: Option<Input>,
    message: String,
    connected: bool,
    quit: bool,
}

impl App {
    async fn refresh_settings(&mut self) {
        match self.psu.settings().await {
            Ok(s) => self.settings = Some(s),
            Err(e) => self.message = format!("error: {e}"),
        }
    }

    fn push_sample(&mut self, status: Status) {
        let t = self.start.elapsed().as_secs_f64();
        for (q, v) in [
            (&mut self.volts, status.measurement.voltage),
            (&mut self.amps, status.measurement.current),
        ] {
            q.push_back((t, v));
            while q.len() > MAX_POINTS {
                q.pop_front();
            }
        }
        self.status = Some(status);
    }

    async fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if mods.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(input) = &mut self.input {
            match code {
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    input.text.pop();
                }
                KeyCode::Char(c) if c.is_ascii_digit() || c == '.' => input.text.push(c),
                KeyCode::Enter => {
                    let (field, text) = (input.field, input.text.clone());
                    self.input = None;
                    self.apply(field, &text).await;
                }
                _ => {}
            }
            return;
        }
        let edit = |field| {
            Some(Input {
                field,
                text: String::new(),
            })
        };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('v') => self.input = edit(Field::Voltage),
            KeyCode::Char('c') => self.input = edit(Field::Current),
            KeyCode::Char('p') => self.input = edit(Field::Ovp),
            KeyCode::Char('k') => self.input = edit(Field::Ocp),
            KeyCode::Char('o') => {
                let on = !self.status.is_some_and(|s| s.output);
                let r = self.psu.set_output(on).await;
                self.report(r, if on { "output on" } else { "output off" });
            }
            KeyCode::Char('r') => {
                let r = self.psu.remote().await;
                self.report(r, "remote mode, front panel locked");
            }
            KeyCode::Char('l') => {
                let r = self.psu.local().await;
                self.report(r, "local mode, front panel unlocked");
            }
            _ => {}
        }
    }

    async fn apply(&mut self, field: Field, text: &str) {
        let Ok(value) = text.parse::<f64>() else {
            self.message = format!("error: `{text}` is not a number");
            return;
        };
        let r = match field {
            Field::Voltage => self.psu.set_voltage(value).await,
            Field::Current => self.psu.set_current(value).await,
            Field::Ovp => self.psu.set_voltage_limit(value).await,
            Field::Ocp => self.psu.set_current_limit(value).await,
        };
        self.report(r, &format!("{} = {value:.3}", field.label()));
        self.refresh_settings().await;
    }

    fn report(&mut self, r: kiprim_dc310s::Result<()>, ok: &str) {
        self.message = match r {
            Ok(()) => ok.to_string(),
            Err(e) => format!("error: {e}"),
        };
    }
}

/// Runs the terminal UI until the user quits.
pub async fn run_tui(
    psu: Dc310s,
    port: String,
    interval_ms: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let identity = match psu.identify().await {
        Ok(i) => format!(
            "{} {} S/N {} FW {}",
            i.manufacturer, i.model, i.serial, i.firmware
        ),
        Err(e) => return Err(format!("no response from {port}: {e}").into()),
    };
    let mut app = App {
        psu: psu.clone(),
        port,
        identity,
        settings: None,
        status: None,
        volts: VecDeque::new(),
        amps: VecDeque::new(),
        start: Instant::now(),
        input: None,
        message: String::new(),
        connected: true,
        quit: false,
    };
    app.refresh_settings().await;

    let monitor = psu.monitor(Duration::from_millis(interval_ms.max(50)));
    let terminal = ratatui::init();
    let result = run(terminal, &mut app, monitor.subscribe()).await;
    ratatui::restore();
    result
}

async fn run(
    mut terminal: DefaultTerminal,
    app: &mut App,
    mut rx: tokio::sync::broadcast::Receiver<Event>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut keys = EventStream::new();
    let mut refresh = interval(Duration::from_secs(2));
    while !app.quit {
        terminal.draw(|f| draw(f, app))?;
        tokio::select! {
            Some(Ok(TermEvent::Key(k))) = keys.next() => {
                if k.kind == KeyEventKind::Press {
                    app.on_key(k.code, k.modifiers).await;
                }
            }
            e = rx.recv(), if app.connected => match e {
                Ok(Event::Sample(s)) => app.push_sample(s.status),
                Ok(Event::Error(e)) => app.message = format!("error: {e}"),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => {
                    app.connected = false;
                    app.message = "connection lost".into();
                }
            },
            _ = refresh.tick(), if app.input.is_none() => app.refresh_settings().await,
        }
    }
    Ok(())
}

fn draw(f: &mut Frame, app: &App) {
    let [header, readouts, charts, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(5),
        Constraint::Min(8),
        Constraint::Length(4),
    ])
    .areas(f.area());

    draw_header(f, header, app);
    draw_readouts(f, readouts, app);
    draw_chart(f, charts, app);
    draw_footer(f, footer, app);
}

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::raw(format!("{}  ({})  ", app.identity, app.port))];
    if !app.connected {
        spans.push(Span::styled(
            "DISCONNECTED",
            Style::new().fg(Color::Red).bold(),
        ));
    } else if let Some(s) = &app.status {
        let (text, color) = match s.detail.map(|d| d.mode) {
            Some(Mode::ConstantVoltage) => ("CV", Color::Green),
            Some(Mode::ConstantCurrent) => ("CC", Color::Yellow),
            Some(Mode::Fault) => ("FAULT", Color::Red),
            Some(Mode::Standby) => ("STANDBY", Color::Gray),
            None if s.output => ("ON", Color::Green),
            None => ("OFF", Color::Gray),
        };
        spans.push(Span::styled(text, Style::new().fg(color).bold()));
        if let Some(d) = s.detail {
            for (on, name) in [
                (d.over_voltage, " OVP"),
                (d.over_current, " OCP"),
                (d.over_temperature, " OTP"),
            ] {
                if on {
                    spans.push(Span::styled(name, Style::new().fg(Color::Red).bold()));
                }
            }
        }
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).block(Block::bordered().title("Kiprim DC310S")),
        area,
    );
}

fn draw_readouts(f: &mut Frame, area: Rect, app: &App) {
    let cols = Layout::horizontal([Constraint::Ratio(1, 3); 3]).split(area);
    let m = app.status.map(|s| s.measurement);
    let set = app.settings;
    let cells = [
        (
            "Voltage",
            m.map(|m| format!("{:.3} V", m.voltage)),
            set.map(|s| format!("set {:.3} V  OVP {:.3} V", s.voltage, s.ovp)),
            Color::Yellow,
        ),
        (
            "Current",
            m.map(|m| format!("{:.3} A", m.current)),
            set.map(|s| format!("set {:.3} A  OCP {:.3} A", s.current, s.ocp)),
            Color::Cyan,
        ),
        (
            "Power",
            m.map(|m| format!("{:.3} W", m.power)),
            None,
            Color::Magenta,
        ),
    ];
    for (col, (title, value, sub, color)) in cols.iter().zip(cells) {
        let lines = vec![
            Line::styled(
                value.unwrap_or_else(|| "--".into()),
                Style::new().fg(color).add_modifier(Modifier::BOLD),
            ),
            Line::styled(sub.unwrap_or_default(), Style::new().fg(Color::Gray)),
        ];
        f.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(title)),
            *col,
        );
    }
}

/// Number of intervals on both Y axes (ticks at 0, 1/3, 2/3 and full scale).
const Y_TICKS: u16 = 3;
/// Width of the right-hand current axis: line, space, "10.0" and " A".
const RIGHT_AXIS_WIDTH: u16 = 8;

/// Voltage on the left axis (0..=30 V), current on the right axis
/// (0..=10 A), both fixed to the supply's range.
///
/// Ratatui's chart has a single Y axis, so the current is plotted scaled onto
/// the voltage axis and the right axis is drawn next to the chart, on the
/// same rows as the left labels.
fn draw_chart(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title("Last 60 s");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [chart_area, right_area] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(RIGHT_AXIS_WIDTH)]).areas(inner);

    let scale = MAX_VOLTAGE / MAX_CURRENT;
    let volts: Vec<(f64, f64)> = app.volts.iter().copied().collect();
    let amps: Vec<(f64, f64)> = app.amps.iter().map(|&(t, a)| (t, a * scale)).collect();
    let now = volts.last().map_or(WINDOW_S, |p| p.0).max(WINDOW_S);
    let x_min = now - WINDOW_S;
    let line = |name: &'static str, color: Color, data| {
        Dataset::default()
            .name(name)
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::new().fg(color))
            .data(data)
    };
    let ticks = |max: f64, decimals: usize| {
        (0..=Y_TICKS)
            .map(move |i| format!("{:.*}", decimals, max * f64::from(i) / f64::from(Y_TICKS)))
    };
    let chart = Chart::new(vec![
        line("Voltage (V)", Color::Yellow, &volts),
        line("Current (A)", Color::Cyan, &amps),
    ])
    .x_axis(
        Axis::default()
            .title("time (s)")
            .bounds([x_min, now])
            .labels(["", ""]),
    )
    .y_axis(
        Axis::default()
            .title(Span::styled("V", Style::new().fg(Color::Yellow)))
            .bounds([0.0, MAX_VOLTAGE])
            .labels(ticks(MAX_VOLTAGE, 0)),
    );
    f.render_widget(chart, chart_area);
    draw_time_axis(f, chart_area);
    draw_right_axis(f, right_area, ticks(MAX_CURRENT, 1));
}

/// Seconds between time-axis ticks.
const X_TICK_S: f64 = 5.0;
/// Seconds between time-axis labels (a multiple of [`X_TICK_S`]).
const X_LABEL_S: f64 = 10.0;

/// Draws a tick every [`X_TICK_S`] on the axis line ratatui rendered, and a
/// label every [`X_LABEL_S`] (fewer if the chart is too narrow). Ratatui's own labels are spread evenly over
/// `width / n` slots, which drifts away from the times they name.
fn draw_time_axis(f: &mut Frame, area: Rect) {
    if area.height < 3 {
        return;
    }
    let axis_row = area.bottom() - 2;
    let label_row = area.bottom() - 1;
    let buf = f.buffer_mut();
    // The Y axis meets the X axis at the corner; the plot starts right of it.
    let Some(corner) = (area.left()..area.right()).find(|&x| buf[(x, axis_row)].symbol() == "└")
    else {
        return;
    };
    let left = corner + 1;
    let width = area.right().saturating_sub(left);
    if width < 2 {
        return;
    }
    let ticks = (WINDOW_S / X_TICK_S).round() as u16;
    let column = |i: u16| left + i * (width - 1) / ticks;
    let label = |i: u16| match ticks - i {
        0 => "0".to_string(),
        n => format!("-{:.0}", f64::from(n) * X_TICK_S),
    };
    // Label every X_LABEL_S if there is room, otherwise every 2nd, 3rd, ...
    // multiple of it that still divides the window evenly.
    let widest = label(0).len().max(label(1).len()) as u16 + 1;
    let base = (X_LABEL_S / X_TICK_S).round() as u16;
    let step = (1..=ticks / base)
        .map(|k| k * base)
        .filter(|step| ticks.is_multiple_of(*step))
        .find(|&step| (width - 1) * step / ticks >= widest)
        .unwrap_or(ticks);

    for i in 0..=ticks {
        let x = column(i);
        buf[(x, axis_row)].set_symbol("┴");
        if !(ticks - i).is_multiple_of(step) {
            continue;
        }
        let text = label(i);
        let len = text.len() as u16;
        // Centre under the tick, kept inside the chart.
        let start = x
            .saturating_sub(len / 2)
            .clamp(area.left(), area.right().saturating_sub(len));
        buf.set_string(start, label_row, &text, Style::new());
    }
}

/// Draws a Y axis line with labels in the same rows ratatui uses for the left
/// axis: the plot covers all rows except the bottom two (x labels and x axis
/// line), and label `i` of `n` sits `i * (height - 1) / (n - 1)` rows above
/// the bottom of the plot.
fn draw_right_axis(f: &mut Frame, area: Rect, labels: impl Iterator<Item = String>) {
    let plot_height = area.height.saturating_sub(2);
    if plot_height < 2 || area.width < 2 {
        return;
    }
    let style = Style::new().fg(Color::Cyan);
    let mut rows = vec![Line::raw("│"); usize::from(plot_height)];
    rows.push(Line::raw("┘"));
    for (i, label) in labels.enumerate() {
        let dy = i as u16 * (plot_height - 1) / Y_TICKS;
        let row = usize::from(plot_height - 1 - dy);
        rows[row] = Line::from(vec![Span::raw("│ "), Span::styled(label, style)]);
    }
    // Unit title on the top row, like the left axis.
    if let Some(top) = rows.first_mut() {
        if top.spans.len() == 1 {
            *top = Line::from(vec![Span::raw("│ "), Span::styled("A", style)]);
        } else {
            top.spans.push(Span::styled(" A", style));
        }
    }
    f.render_widget(Paragraph::new(rows), area);
}

fn draw_footer(f: &mut Frame, area: Rect, app: &App) {
    let first = match &app.input {
        Some(i) => Line::from(vec![
            Span::styled(format!("{}: ", i.field.label()), Style::new().bold()),
            Span::raw(i.text.clone()),
            Span::styled("_", Style::new().add_modifier(Modifier::SLOW_BLINK)),
            Span::styled("   Enter apply, Esc cancel", Style::new().fg(Color::Gray)),
        ]),
        None => Line::styled(
            app.message.clone(),
            Style::new().fg(if app.message.starts_with("error") {
                Color::Red
            } else {
                Color::Green
            }),
        ),
    };
    let help = Line::styled(
        "v voltage  c current  p OVP  k OCP  o output on/off  r remote  l local  q quit",
        Style::new().fg(Color::Gray),
    );
    f.render_widget(
        Paragraph::new(vec![first, help]).block(Block::bordered()),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiprim_dc310s::{Detail, Measurement};
    use ratatui::{Terminal, backend::TestBackend};

    #[tokio::test]
    async fn draws_with_and_without_data() {
        let (a, _b) = tokio::io::duplex(64);
        let mut app = App {
            psu: Dc310s::from_stream(a),
            port: "test".into(),
            identity: "KIPRIM DC310S".into(),
            settings: None,
            status: None,
            volts: VecDeque::new(),
            amps: VecDeque::new(),
            start: Instant::now(),
            input: None,
            message: String::new(),
            connected: true,
            quit: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();

        for i in 0..50 {
            app.push_sample(Status {
                measurement: Measurement {
                    voltage: 5.0,
                    current: i as f64 / 10.0,
                    power: 1.0,
                },
                output: true,
                detail: Some(Detail {
                    over_voltage: false,
                    over_current: true,
                    over_temperature: false,
                    mode: Mode::ConstantCurrent,
                }),
            });
        }
        app.input = Some(Input {
            field: Field::Voltage,
            text: "3.3".into(),
        });
        terminal.draw(|f| draw(f, &app)).unwrap();
        // also a tiny terminal must not panic
        let mut small = Terminal::new(TestBackend::new(20, 5)).unwrap();
        small.draw(|f| draw(f, &app)).unwrap();
    }

    fn empty_app() -> App {
        let (a, b) = tokio::io::duplex(64);
        std::mem::forget(b);
        App {
            psu: Dc310s::from_stream(a),
            port: "test".into(),
            identity: String::new(),
            settings: None,
            status: None,
            volts: VecDeque::new(),
            amps: VecDeque::new(),
            start: Instant::now(),
            input: None,
            message: String::new(),
            connected: true,
            quit: false,
        }
    }

    /// Renders an empty chart; `SHOW_CHART=1` prints it.
    fn render_chart(width: u16, height: u16) -> Vec<String> {
        let app = empty_app();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw_chart(f, f.area(), &app)).unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        if std::env::var_os("SHOW_CHART").is_some() {
            eprintln!("{}", rows.join("\n"));
        }
        rows
    }

    /// Both axes must put their labels on the same rows.
    #[tokio::test]
    async fn right_axis_lines_up_with_left_axis() {
        let rows = render_chart(60, 16);
        for (left, right) in [("30", "10.0"), ("20", "6.7"), ("10", "3.3"), ("0 ", "0.0")] {
            let row = rows
                .iter()
                .position(|r| r.chars().skip(1).collect::<String>().starts_with(left))
                .unwrap();
            assert!(
                rows[row].contains(right),
                "{left} and {right} on different rows"
            );
        }
    }

    /// A tick every 5 s; at normal width every tick is labelled, under its tick.
    #[tokio::test]
    async fn time_axis_ticks_every_five_seconds_labels_every_ten() {
        let rows = render_chart(100, 16);
        let axis: Vec<char> = rows[rows.len() - 3].chars().collect();
        let labels: Vec<char> = rows[rows.len() - 2].chars().collect();
        let ticks: Vec<usize> = (0..axis.len()).filter(|&x| axis[x] == '┴').collect();
        assert_eq!(ticks.len(), 13);
        for (i, &x) in ticks.iter().enumerate() {
            let want = match 12 - i {
                0 => "0".to_string(),
                n if n % 2 == 1 => String::new(),
                n => format!("-{}", n * 5),
            };
            // The label covers the tick column.
            let start = (0..=x)
                .rev()
                .find(|&c| labels[c] == ' ')
                .map_or(0, |c| c + 1);
            let text: String = labels[start.min(x)..]
                .iter()
                .take_while(|c| **c != ' ')
                .collect();
            assert_eq!(text, want, "label under tick {i}");
        }
        // Narrow charts keep all ticks but label fewer of them.
        let rows = render_chart(40, 12);
        let axis = &rows[rows.len() - 3];
        assert_eq!(axis.matches('┴').count(), 13);
    }
}
