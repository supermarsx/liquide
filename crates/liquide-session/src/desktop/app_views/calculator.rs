//! An in-process four-function calculator using the desktop's real widget seam.

use liquide_interop::{
    AppContentProvider, AppContentView, AppKey, AppTextInput, AppView, AppWidget, AppWidgetAction,
    AppWidgetModel, ButtonKind, ContentKind, ContentRow,
};

pub(super) const APP_ID: &str = "com.liquide.apps.calculator";
const MAX_INPUT: usize = 96;
const DISPLAY_CHARS: usize = 28;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Calculation {
    #[default]
    Input,
    Result(f64),
    Invalid,
    DivisionByZero,
    OutOfRange,
}

#[derive(Default)]
pub(super) struct Calculator {
    // All stored input is ASCII; UTF-8 input is mapped to ASCII before insertion.
    input: String,
    calculation: Calculation,
}

impl Calculator {
    fn display(&self) -> String {
        match self.calculation {
            Calculation::Invalid => "Invalid expression".into(),
            Calculation::DivisionByZero => "Cannot divide by zero".into(),
            Calculation::OutOfRange => "Result out of range".into(),
            Calculation::Result(x) if x == 0.0 => "0".into(),
            Calculation::Result(x) if x.abs() >= 1e12 || x.abs() < 1e-8 => format!("{x:.10e}"),
            Calculation::Result(x) => format!("{x:.12}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .into(),
            Calculation::Input if self.input.is_empty() => "0".into(),
            Calculation::Input if self.input.len() > DISPLAY_CHARS => {
                format!("…{}", &self.input[self.input.len() - DISPLAY_CHARS..])
            }
            Calculation::Input => self.input.clone(),
        }
    }

    fn clear(&mut self) -> bool {
        let changed = self.calculation != Calculation::Input || !self.input.is_empty();
        self.calculation = Calculation::Input;
        self.input.clear();
        changed
    }

    fn backspace(&mut self) -> bool {
        if self.calculation != Calculation::Input {
            return self.clear();
        }
        self.input.pop().is_some()
    }

    fn equals(&mut self) -> bool {
        if self.calculation != Calculation::Input || self.input.is_empty() {
            return false;
        }
        self.calculation = match evaluate(self.input.as_bytes()) {
            Ok(value) => Calculation::Result(value),
            Err(error) => error,
        };
        true
    }

    fn press(&mut self, ch: char) -> bool {
        let ch = match ch {
            'c' | 'C' => return self.clear(),
            '=' | '\r' | '\n' => return self.equals(),
            '−' => '-',
            '×' => '*',
            '÷' => '/',
            '0'..='9' | '.' | '+' | '-' | '*' | '/' => ch,
            _ => return false,
        };
        if self.calculation != Calculation::Input {
            let previous = std::mem::take(&mut self.calculation);
            self.input.clear();
            // An operator continues with the exact previous numeric value, not
            // the display's rounded text. A digit starts a new calculation.
            if let Calculation::Result(value) = previous {
                if matches!(ch, '+' | '-' | '*' | '/') {
                    self.input = format!("{value:e}");
                }
            }
        }
        if self.input.len() == MAX_INPUT {
            return false;
        }
        self.input.push(ch);
        true
    }
}

impl AppTextInput for Calculator {
    fn handle_text(&mut self, text: &str) -> bool {
        let mut changed = false;
        for ch in text.chars().take(MAX_INPUT * 2) {
            changed |= self.press(ch);
        }
        changed
    }

    fn handle_key(&mut self, key: &AppKey) -> bool {
        match key {
            AppKey::Enter => self.equals(),
            AppKey::Escape | AppKey::Delete => self.clear(),
            AppKey::Backspace => self.backspace(),
            AppKey::Char(ch) => self.press(*ch),
            _ => false,
        }
    }
}

impl AppContentProvider for Calculator {
    fn content_view(&self, _cols: u32, _rows: u32) -> AppContentView {
        let mut view = AppContentView::new(ContentKind::Document);
        view.rows.push(ContentRow::plain(self.display()));
        view.rows
            .push(ContentRow::plain("Type an expression and press Enter."));
        view
    }
}

fn button(id: &str, label: &str) -> AppWidget {
    AppWidget::Button {
        id: id.into(),
        label: label.into(),
        kind: if id == "equals" {
            ButtonKind::Primary
        } else {
            ButtonKind::Normal
        },
        icon: None,
    }
}

impl AppView for Calculator {
    fn app_id(&self) -> &str {
        APP_ID
    }

    fn reserves_widget_key(&self, key: &AppKey) -> bool {
        matches!(
            key,
            AppKey::Enter
                | AppKey::Escape
                | AppKey::Delete
                | AppKey::Backspace
                | AppKey::Char('0'..='9' | '.' | '+' | '-' | '*' | '/' | '=' | 'c' | 'C')
        )
    }

    fn widget_model(&self) -> Option<AppWidgetModel> {
        let mut root = vec![AppWidget::LiveLabel {
            key: "display".into(),
            text: self.display(),
        }];
        for row in [
            [("7", "7"), ("8", "8"), ("9", "9"), ("divide", "÷")],
            [("4", "4"), ("5", "5"), ("6", "6"), ("multiply", "×")],
            [("1", "1"), ("2", "2"), ("3", "3"), ("subtract", "−")],
            [("0", "0"), ("decimal", "."), ("equals", "="), ("add", "+")],
        ] {
            root.push(AppWidget::Toolbar {
                children: row
                    .into_iter()
                    .map(|(id, label)| button(id, label))
                    .collect(),
            });
        }
        root.push(AppWidget::Toolbar {
            children: vec![button("clear", "Clear"), button("backspace", "Backspace")],
        });
        Some(AppWidgetModel::with_root(root))
    }

    fn apply_action(&mut self, action: &AppWidgetAction) -> bool {
        if action.name != "click" {
            return false;
        }
        match action.widget.as_str() {
            "clear" => self.clear(),
            "backspace" => self.backspace(),
            "add" => self.press('+'),
            "subtract" => self.press('-'),
            "multiply" => self.press('*'),
            "divide" => self.press('/'),
            "decimal" => self.press('.'),
            "equals" => self.equals(),
            id if id.len() == 1 && id.as_bytes()[0].is_ascii_digit() => {
                self.press(id.as_bytes()[0] as char)
            }
            _ => false,
        }
    }
}

type CalcResult = Result<f64, Calculation>;

fn finite(value: f64) -> CalcResult {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Calculation::OutOfRange)
    }
}

/// Decimal literals, unary signs, and the four arithmetic operations. Two
/// iterative precedence levels; no evaluation of general code and no recursion.
fn evaluate(mut rest: &[u8]) -> CalcResult {
    let mut value = term(&mut rest)?;
    while let Some((&op, tail)) = rest.split_first() {
        if !matches!(op, b'+' | b'-') {
            return Err(Calculation::Invalid);
        }
        rest = tail;
        let rhs = term(&mut rest)?;
        value = finite(if op == b'+' { value + rhs } else { value - rhs })?;
    }
    Ok(value)
}

fn term(rest: &mut &[u8]) -> CalcResult {
    let mut value = number(rest)?;
    while let Some((&op, tail)) = rest.split_first() {
        if !matches!(op, b'*' | b'/') {
            break;
        }
        *rest = tail;
        let rhs = number(rest)?;
        if op == b'/' && rhs == 0.0 {
            return Err(Calculation::DivisionByZero);
        }
        value = finite(if op == b'*' { value * rhs } else { value / rhs })?;
    }
    Ok(value)
}

fn number(rest: &mut &[u8]) -> CalcResult {
    let mut end = usize::from(matches!(rest.first(), Some(b'+' | b'-')));
    while matches!(rest.get(end), Some(b'0'..=b'9' | b'.')) {
        end += 1;
    }
    // Scientific notation is used internally when continuing from a result.
    if rest.get(end) == Some(&b'e') {
        end += 1;
        if matches!(rest.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        while matches!(rest.get(end), Some(b'0'..=b'9')) {
            end += 1;
        }
    }
    let (token, tail) = rest.split_at(end);
    let parsed = std::str::from_utf8(token)
        .ok()
        .and_then(|token| token.parse::<f64>().ok())
        .ok_or(Calculation::Invalid)?;
    *rest = tail;
    finite(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator_app_view_keyboard_and_widget_clicks() {
        let mut view: Box<dyn AppView> = Box::<Calculator>::default();
        assert!(view.handle_text("2+3×4"));
        assert!(view.handle_key(&AppKey::Enter));
        assert_eq!(view.content_view(32, 4).rows[0].text, "14");

        assert!(view.apply_action(&AppWidgetAction::new("divide", "click", "")));
        assert!(view.apply_action(&AppWidgetAction::new("2", "click", "")));
        assert!(view.apply_action(&AppWidgetAction::new("equals", "click", "")));
        let model = view.widget_model().unwrap();
        assert_eq!(
            model.root[0],
            AppWidget::LiveLabel {
                key: "display".into(),
                text: "7".into()
            }
        );
        assert!(view.handle_key(&AppKey::Escape));
        assert_eq!(view.content_view(32, 4).rows[0].text, "0");
    }

    #[test]
    fn calculator_app_view_input_bounds_and_error_recovery() {
        let mut calc = Calculator::default();
        assert!(calc.handle_text("1/0="));
        assert_eq!(calc.display(), "Cannot divide by zero");
        assert!(calc.handle_text("-2.5*4="));
        assert_eq!(calc.display(), "-10");
        assert!(calc.handle_text("123"));
        assert!(calc.apply_action(&AppWidgetAction::new("backspace", "click", "")));
        assert_eq!(calc.display(), "12");
        assert!(calc.handle_text(&"9".repeat(MAX_INPUT * 20)));
        assert_eq!(calc.input.len(), MAX_INPUT);
        assert!(calc.display().chars().count() <= DISPLAY_CHARS + 1);
        assert!(!calc.apply_action(&AppWidgetAction::new("bogus", "click", "")));
        assert!(!calc.apply_action(&AppWidgetAction::new("1", "change", "")));
        assert_eq!(evaluate(b"1e308*10").err(), Some(Calculation::OutOfRange));
    }
}
