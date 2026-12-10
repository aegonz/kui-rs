//! [`RawFacts`]: a locale's facts as the OS gives them, before KUI derives
//! anything from them.
//!
//! Strings and numbers only: separators, affixes and patterns as text,
//! names, words, and the OS's own output for ranges of dates. Whoever reads
//! the OS fills one (kui-host on macOS; a fixture in tests), and everything
//! KUI formats is derived from it here, on any platform.

/// The four number styles whose affixes a locale has, in the order
/// [`RawFacts::styles`] holds them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum NumberStyle {
    /// A plain number (`1,234.5`).
    Decimal,
    /// A ratio shown in hundredths (`12.5%`).
    Percent,
    /// An amount of money (`$1,234.50`).
    Currency,
    /// An amount of money whose negative form is the accountants'
    /// (`($1,234.50)` in some locales, the plain minus in others).
    Accounting,
}

impl NumberStyle {
    /// Every style, in [`RawFacts::styles`]' order.
    pub const ALL: [Self; 4] = [
        Self::Decimal,
        Self::Percent,
        Self::Currency,
        Self::Accounting,
    ];

    /// The style's name in a fixture's keys (`decimal`).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Decimal => "decimal",
            Self::Percent => "percent",
            Self::Currency => "currency",
            Self::Accounting => "accounting",
        }
    }
}

/// One number style's affixes, grouping and patterns, as the OS gives them.
///
/// The money styles' are read with the currency symbol set to `¤`, so one
/// read serves every currency: the symbol's place is that `¤`. The grouping
/// sizes are the style's own: en_IN groups money in lakhs (`₹10,00,000.00`)
/// and accounting in thousands (`₹1,000,000.00`).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct StyleFacts {
    /// Before a positive number.
    pub positive_prefix: String,
    /// After a positive number.
    pub positive_suffix: String,
    /// Before a negative number (the minus sign, or an opening parenthesis).
    pub negative_prefix: String,
    /// After a negative number.
    pub negative_suffix: String,
    /// The positive pattern (`#,##0.###`), in the OS's pattern syntax.
    pub positive_format: String,
    /// The negative pattern.
    pub negative_format: String,
    /// Digits in the group next to the decimal mark (3).
    pub grouping_size: u8,
    /// Digits in each further group (2 in Indian grouping), 0 for the same
    /// as the first.
    pub secondary_grouping_size: u8,
}

/// One currency, as a locale names and writes it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct CurrencyFacts {
    /// The ISO 4217 code (`EUR`).
    pub code: String,
    /// The symbol the locale writes for it (`€`, `CHF`, `CA$`).
    pub symbol: String,
    /// Its name in the locale's language (`Euro`); empty when the OS has
    /// none.
    pub name: String,
    /// Its default number of decimals (0 for the yen, 3 for the Kuwaiti
    /// dinar).
    pub digits: u8,
    /// Whether the OS lists it among the currencies in common use.
    pub common: bool,
    /// Whether the symbol's first and last characters are symbols or
    /// separators, by the OS's character sets: an edge that is neither,
    /// next to a digit, gets a space (currency spacing).
    pub symbol_edges: [bool; 2],
}

/// A locale's facts as the OS gives them.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RawFacts {
    /// The identifier (`de_DE`).
    pub id: String,
    /// The language code (`de`).
    pub language: String,
    /// The region code (`DE`); empty when the locale names none.
    pub region: String,
    /// The calendar the locale uses by default (`gregorian`). KUI formats
    /// the Gregorian calendar whatever this says.
    pub calendar: String,
    /// The decimal style's decimal mark.
    pub decimal: String,
    /// The decimal style's grouping mark.
    pub grouping: String,
    /// The money styles' decimal mark.
    pub currency_decimal: String,
    /// The money styles' grouping mark.
    pub currency_grouping: String,
    /// The fewest digits in front of the first group for grouping to apply
    /// (2 writes 1234 ungrouped and 12,345 grouped); 0 when the OS gives
    /// none, which groups like 1.
    pub minimum_grouping_digits: u8,
    /// The digits 0 to 9 as the locale writes them, one formatted number
    /// each.
    pub digits: [String; 10],
    /// The minus sign.
    pub minus: String,
    /// The plus sign.
    pub plus: String,
    /// The percent sign.
    pub percent: String,
    /// Each style's affixes, grouping sizes and patterns, in
    /// [`NumberStyle::ALL`]'s order.
    pub styles: [StyleFacts; 4],
    /// The locale's own currency (`EUR`).
    pub currency: String,
    /// Every currency the OS knows, sorted by code.
    pub currencies: Vec<CurrencyFacts>,
    /// Date and time patterns in the OS's pattern syntax, by form: the
    /// sample set's styles and templates (`samples::DATE_STYLES`,
    /// `samples::TEMPLATES`), in that order.
    pub patterns: Vec<(String, String)>,
    /// Month names, format form, wide (`January`): 12.
    pub months: Vec<String>,
    /// Month names, format form, short (`Jan`).
    pub months_short: Vec<String>,
    /// Month names, standalone form, wide.
    pub months_standalone: Vec<String>,
    /// Month names, standalone form, short.
    pub months_standalone_short: Vec<String>,
    /// Month names, standalone form, narrow (`J`).
    pub months_standalone_narrow: Vec<String>,
    /// Weekday names, format form, wide, Sunday first: 7.
    pub weekdays: Vec<String>,
    /// Weekday names, format form, short.
    pub weekdays_short: Vec<String>,
    /// Weekday names, format form, narrow.
    pub weekdays_narrow: Vec<String>,
    /// Weekday names, standalone form, wide.
    pub weekdays_standalone: Vec<String>,
    /// Weekday names, standalone form, short.
    pub weekdays_standalone_short: Vec<String>,
    /// Weekday names, standalone form, narrow.
    pub weekdays_standalone_narrow: Vec<String>,
    /// The morning's day period (`AM`).
    pub am: String,
    /// The afternoon's day period (`PM`).
    pub pm: String,
    /// The eras, short (`BC`, `AD`).
    pub eras: Vec<String>,
    /// The eras, long.
    pub eras_long: Vec<String>,
    /// The first day of the week, 1 for Sunday to 7 for Saturday.
    pub first_weekday: u8,
    /// The fewest days of a year's first week.
    pub min_days_in_first_week: u8,
    /// Days from today as named words where the locale has a name
    /// (`yesterday`), else as the numeric words, for each of
    /// `samples::RELATIVE_NAMED`, at the start of a sentence.
    pub relative_named: Vec<(i8, String)>,
    /// Days from today as numeric words (`in 3 days`), for each of
    /// `samples::RELATIVE_DAYS`, at the start of a sentence.
    pub relative_numeric: Vec<(i8, String)>,
    /// The OS's own output for `samples::RANGES`, by skeleton
    /// (`samples::RANGE_SKELETONS`): what interval patterns are recovered
    /// from.
    pub ranges: Vec<(String, Vec<String>)>,
}
