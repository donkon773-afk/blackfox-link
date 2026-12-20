//! Шаблон чата из `tokenizer.chat_template`: список сообщений → текст для модели.

use minijinja::{context, Environment, Error, ErrorKind};

use crate::EngineError;

/// `thinking` — переменная `enable_thinking` шаблонов с рассуждениями; `None` — не задана.
pub fn render(
    template: &str,
    messages: &[(String, String)],
    thinking: Option<bool>,
) -> Result<String, EngineError> {
    let failed = |e: Error| EngineError::Request(bflink_i18n::trs(format!("шаблон чата: {e}")));
    let mut env = Environment::new();
    // те же настройки пробелов, что у transformers
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env.add_function("raise_exception", |text: String| -> Result<String, Error> {
        Err(Error::new(ErrorKind::InvalidOperation, text))
    });
    env.add_function("strftime_now", |format: String| -> Result<String, Error> {
        if format != "%Y-%m-%d" {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                bflink_i18n::tr("strftime_now: поддержан только формат %Y-%m-%d"),
            ));
        }
        Ok(today())
    });
    env.add_template("chat", template).map_err(failed)?;
    let messages: Vec<_> = messages
        .iter()
        .map(|(role, content)| context! { role => role, content => content })
        .collect();
    let values = match thinking {
        Some(on) => context! {
            messages => messages, add_generation_prompt => true, enable_thinking => on,
        },
        None => context! { messages => messages, add_generation_prompt => true },
    };
    env.get_template("chat")
        .and_then(|t| t.render(values))
        .map_err(failed)
}

/// Сегодняшняя дата по UTC, `ГГГГ-ММ-ДД` (llama.cpp берёт местное время — около полуночи даты расходятся).
fn today() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (year, month, day) = civil((seconds / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Дата по номеру дня от 1970-01-01 (алгоритм Говарда Хиннанта).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_methods_and_namespace_work() {
        let template = "{%- set ns = namespace(n=0) %}{% for m in messages %}\n\
            <{{ m.role }}>{{ m.content.split('|')[-1].strip() }}\n\
            {% endfor %}{% if add_generation_prompt %}>{% endif %}";
        let messages = [("user".to_string(), "a| b ".to_string())];
        assert_eq!(render(template, &messages, None).unwrap(), "<user>b\n>");
    }

    #[test]
    fn day_numbers_become_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(civil(20_089), (2025, 1, 1));
    }

    #[test]
    fn errors_from_the_template_are_reported() {
        let messages = [("user".to_string(), String::new())];
        let e = render("{{ raise_exception('так нельзя') }}", &messages, None).unwrap_err();
        assert!(e.to_string().contains("так нельзя"));
    }
}
