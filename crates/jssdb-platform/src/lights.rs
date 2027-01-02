//! `Ampeln`: whether a figure is good, needs a look or is bad, by limits that the model names.

/// What people see beside a number. Never the colour alone: the page gives each a shape of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    Green,
    Yellow,
    Red,
}

impl Colour {
    pub fn name(self) -> &'static str {
        match self {
            Colour::Green => "gruen",
            Colour::Yellow => "gelb",
            Colour::Red => "rot",
        }
    }

    /// The same for people.
    pub fn label(self) -> &'static str {
        if self == Colour::Green { "grün" } else { self.name() }
    }
}

/// From one number to another, both included, each with how the model writes it.
pub type Span = (Option<(f64, String)>, Option<(f64, String)>);

/// The limits for one figure. What is in neither range is red.
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    green: Span,
    yellow: Option<Span>,
    /// Whether sums have a light too, if the model says so.
    pub sums: Option<bool>,
    pub line: usize,
}

impl Light {
    /// `limits` are `gruen_ab`, `gruen_bis`, `gelb_ab` and `gelb_bis`.
    pub fn new(limits: [Option<(f64, String)>; 4], sums: Option<bool>, line: usize) -> Result<Light, String> {
        let [green_from, green_to, yellow_from, yellow_to] = limits;
        if green_from.is_none() && green_to.is_none() {
            return Err("eine Ampel braucht 'gruen_ab' oder 'gruen_bis'".into());
        }
        if let (Some(a), Some(b)) = (&green_from, &green_to) && a.0 > b.0 {
            return Err("'gruen_ab' liegt über 'gruen_bis'".into());
        }
        for (green, yellow, end, below) in [(&green_from, &yellow_from, "ab", true), (&green_to, &yellow_to, "bis", false)] {
            match (green, yellow) {
                (None, Some(_)) => return Err(format!("'gelb_{end}' braucht 'gruen_{end}'")),
                (Some(g), Some(y)) if (y.0 < g.0) != below || y.0 == g.0 => {
                    return Err(format!("'gelb_{end}' muss {} 'gruen_{end}' liegen", if below { "unter" } else { "über" }));
                }
                _ => {}
            }
        }
        let yellow = (yellow_from.is_some() || yellow_to.is_some()).then(|| (yellow_from.or_else(|| green_from.clone()), yellow_to.or_else(|| green_to.clone())));
        Ok(Light { green: (green_from, green_to), yellow, sums, line })
    }

    pub fn of(&self, v: f64) -> Colour {
        let inside = |(from, to): &Span| from.as_ref().is_none_or(|f| v >= f.0) && to.as_ref().is_none_or(|t| v <= t.0);
        if inside(&self.green) {
            Colour::Green
        } else if self.yellow.as_ref().is_some_and(inside) {
            Colour::Yellow
        } else {
            Colour::Red
        }
    }

    /// The limits as people read them. `number` writes one.
    pub fn text(&self, number: impl Fn(&str) -> String) -> String {
        let span = |(from, to): &Span| match (from, to) {
            (Some(a), Some(b)) => format!("von {} bis {}", number(&a.1), number(&b.1)),
            (Some(a), None) => format!("ab {}", number(&a.1)),
            (None, Some(b)) => format!("bis {}", number(&b.1)),
            (None, None) => String::new(),
        };
        let yellow = self.yellow.as_ref().map_or(String::new(), |y| format!(", gelb {}", span(y)));
        format!("grün {}{yellow}, sonst rot", span(&self.green))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light(limits: [Option<&str>; 4]) -> Result<Light, String> {
        Light::new(limits.map(|l| l.map(|t| (t.parse().unwrap(), t.to_string()))), None, 0)
    }

    #[test]
    fn limits_belong_to_the_better_colour() {
        let colours = |l: &Light, all: &[f64]| all.iter().map(|v| l.of(*v).name()).collect::<Vec<_>>().join(" ");
        let more = light([Some("20"), None, Some("10"), None]).unwrap();
        assert_eq!(colours(&more, &[20.1, 20.0, 19.9, 10.0, 9.9, -5.0]), "gruen gruen gelb gelb rot rot");
        assert_eq!(more.text(|t| t.into()), "grün ab 20, gelb ab 10, sonst rot");
        let less = light([None, Some("100"), None, Some("120")]).unwrap();
        assert_eq!(colours(&less, &[-1.0, 100.0, 100.5, 120.0, 121.0]), "gruen gruen gelb gelb rot");
        let both = light([Some("95"), Some("105"), Some("90"), None]).unwrap();
        assert_eq!(colours(&both, &[89.0, 90.0, 95.0, 105.0, 106.0]), "rot gelb gruen gruen rot");
        assert_eq!(both.text(|t| t.into()), "grün von 95 bis 105, gelb von 90 bis 105, sonst rot");
        assert_eq!(colours(&light([Some("0"), None, None, None]).unwrap(), &[0.0, -0.0, -0.1]), "gruen gruen rot");
    }

    #[test]
    fn limits_that_contradict_each_other_are_refused() {
        for (limits, want) in [
            ([None, None, Some("1"), None], "braucht 'gruen_ab' oder 'gruen_bis'"), ([Some("5"), Some("1"), None, None], "über 'gruen_bis'"),
            ([Some("5"), None, Some("6"), None], "'gelb_ab' muss unter"), ([Some("5"), None, Some("5"), None], "'gelb_ab' muss unter"),
            ([None, Some("5"), None, Some("4")], "'gelb_bis' muss über"), ([Some("5"), None, None, Some("9")], "'gelb_bis' braucht 'gruen_bis'"),
        ] {
            assert!(light(limits).unwrap_err().contains(want), "{limits:?}");
        }
    }
}
