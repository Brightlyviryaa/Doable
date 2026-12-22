//! What each plan allows, unless the platform's admins changed it.

pub const PLANS: &[&str] = &["free", "pro", "business", "enterprise"];

/// `None` is without a limit.
#[derive(Clone, Copy)]
pub struct Limits {
    pub projects: Option<i64>,
    pub members: Option<i64>,
    pub daily_credits: Option<i64>,
    pub monthly_credits: Option<i64>,
    pub file_size: i64,
    pub domains: bool,
    pub analytics: bool,
    pub support: bool,
}

const MB: i64 = 1024 * 1024;

pub fn limits(plan: &str) -> Limits {
    let plus = |projects, members, daily, monthly, file_size, support| Limits {
        projects,
        members,
        daily_credits: daily,
        monthly_credits: monthly,
        file_size,
        domains: true,
        analytics: true,
        support,
    };
    match plan {
        "pro" => plus(Some(25), Some(5), Some(50), Some(500), 25 * MB, false),
        "business" => plus(Some(100), Some(25), Some(200), Some(3000), 100 * MB, true),
        "enterprise" => plus(None, None, None, None, 500 * MB, true),
        _ => Limits {
            domains: false,
            analytics: false,
            ..plus(Some(3), Some(1), Some(5), Some(0), 5 * MB, false)
        },
    }
}

impl Limits {
    /// The most credits for a day and for a month, as the database keeps them.
    pub fn credits(&self) -> [i64; 2] {
        [self.daily_credits, self.monthly_credits].map(|credits| credits.unwrap_or(i32::MAX.into()))
    }
}
