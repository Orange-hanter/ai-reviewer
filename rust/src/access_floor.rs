//! Нижняя граница severity для обхода входа и открытого доступа (RFC 26).
//!
//! Модель ставит такому дефекту minor, когда для атаки нужно ещё одно условие, и гейт на него не
//! смотрит. Находка этого класса становится major и идёт к verifier'у как любой major; блокирует её
//! только его `verified` (см. `cluster_findings`).
//!
//! Класс узкий намеренно: большинство замечаний о доступе люди отклоняют как «так задумано». Поэтому
//! смотрим только заголовок — он называет сам дефект, а текст упоминает доступ и по другим поводам.

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::findings::{js_truthy, BLAST_FINDING_SOURCE};

/// Что поднять: индекс находки, сработавшее правило, прежняя severity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Raise {
    pub index: usize,
    pub rule: &'static str,
    pub from: String,
}

// Промежуток между частями фразы. Точка обрывает его, только если за ней пробел или конец: в
// «открыт на storybook.example.com без аутентификации» она внутри имени.
const GAP: &str = r"(?:[^.\n]|\.\S)";
const ANY_RU: &str = r"\bлюб(?:ой|ая|ую|ые|ым|ого)";
// «Ключ» и «код» сами по себе — не данные входа: «принимает любой ключ объекта», «любой код ответа».
const CRED_RU: &str = r"(?:парол\w*|токен\w*|пин(?:-?код)?\w*|pin\b|подпис\w*|(?:api|апи)[- ]?ключ\w*|jwt|код\w*\s+(?:подтвержд\w*|входа|2fa|otp))";
const CRED_EN: &str = r"(?:passwords?|(?:(?:access|refresh|auth|bearer|session|api|csrf|valid|invalid|expired)\s+)?tokens?|pins?|signatures?|api[- ]?keys?|jwts?|credentials?|(?:otp|2fa|verification|login)\s+codes?)";
// «без вход(а)», но не «без входных данных».
const AUTH_RU: &str = r"(?:аутентификац\w*|авторизац\w*|логин\w*|входа?\b|jwt|токен\w*|парол\w*)";
const AUTH_EN: &str = r"(?:authentication|authenticating|authorization|auth|login|log-in|logging in|jwts?|tokens?|passwords?|credentials?)";
// Чем может продолжаться фраза после слова о входе: «without login page», «any password length» — о другом.
const TAIL_EN: &str = r"(?:\s*$|\s*[^\w\s]|\s+(?:checks?|required|needed|middleware|guards?|when|if|while|for|because|after|on|in|as|and|or|from|via|by|at|to|through)\b)";
const ANON_EN: &str = r"(?:unauthenticated|unauthori[sz]ed|anonymous)";
const WHO_EN: &str = r"(?:users?|visitors?|requests?|callers?|clients?)";
// Целые слова: «проверка правил» и «проверка доступности» — не о правах.
const CHECK_RU: &str = r"проверк\w+\s+(?:прав|права|рол[ьией]|ролей|доступа?|парол[ья]|паролей)\b";

fn compile(patterns: &[String]) -> Vec<Regex> {
    patterns
        .iter()
        .map(|p| Regex::new(&format!("(?i){p}")).expect("шаблон RFC 26"))
        .collect()
}

fn rules() -> &'static [(&'static str, Vec<Regex>)] {
    static RULES: OnceLock<Vec<(&'static str, Vec<Regex>)>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            // проверка принимает любые данные входа
            ("any_credential", compile(&[
                format!(r"{ANY_RU}\s+{CRED_RU}{GAP}{{0,30}}(?:проход|прин|подойд|подход|верн|валид)"),
                format!(r"\b(?:проход\w*|прин\w*|пройти|пропуска\w*){GAP}{{0,25}}{ANY_RU}\s+{CRED_RU}"),
                format!(r"\b(?:any|every|arbitrary)\s+{CRED_EN}\s+(?:\w+\s+){{0,3}}(?:pass|accept|valid|work|succeed)"),
                format!(r"\b(?:accept(?:s|ed|ing)?|pass(?:es)?|allows?|authenticates?)\b{GAP}{{0,30}}\b(?:any|every|arbitrary)\s+{CRED_EN}{TAIL_EN}"),
            ])),
            // открыто без входа
            ("open_access", compile(&[
                format!(r"\b(?:открыт\w*|доступ(?:ен|на|но|ны)|отда[её]тся|отдаются|публич\w*)\b{GAP}{{0,60}}\bбез\s+{AUTH_RU}"),
                format!(r"\bбез\s+{AUTH_RU}{GAP}{{0,60}}\b(?:открыт\w*|доступ(?:ен|на|но|ны)\b)"),
                r"\b(?:(?:неаутентифицированн|неавторизованн|анонимн)\w*\s+(?:пользовател|посетител|клиент|запрос|гост)\w*|анонимы?)\s+(?:(?:может|могут)\s+(?:про)?(?:чита|честь|смотр|видеть|увид|получить доступ|измен|удал|созда|скача|вызва|откры|запис)|чита[ею]т|получа[ею]т доступ)".into(),
                format!(r"\b(?:open|exposed|reachable|accessible|served|public(?:ly)?|available)\b{GAP}{{0,60}}\b(?:without|with\s+no|(?:requires?|needs?)\s+no)\s+(?:any\s+|an?\s+)?{AUTH_EN}(?:\s+(?:tokens?|credentials?|headers?|cookies?|verification))?{TAIL_EN}"),
                format!(r"\b{ANON_EN}\s+{WHO_EN}\s+(?:can|could|may)\s+(?:\w+ly\s+)?(?:read|access|see|view|list|reach|download|fetch|call|create|update|delete|modify|change|write|upload|trigger|invoke|open|obtain|submit|edit|enumerate|query|send|execute|run|bypass)\b"),
                format!(r"\b(?:allows?|permits?|grants?)\s+(?:\w+\s+){{0,2}}{ANON_EN}\s+(?:access|{WHO_EN})\b"),
                format!(r"\b(?:exposed|open|reachable|accessible|available)\s+(?:\w+\s+){{0,2}}(?:to|by|for)\s+(?:any\s+|all\s+)?{ANON_EN}\s+{WHO_EN}\b"),
            ])),
            // обход входа или проверки прав
            ("bypass", compile(&[
                format!(r"\bоб(?:ход\w*|ойти)\s+(?:\w+\s+)?(?:аутентификац|авторизац|{CHECK_RU}|рол\w+ гейт|rbac|venue-проверк|2fa|totp)"),
                format!(r"\b(?:аутентификаци\w*|авторизаци\w*|{CHECK_RU}){GAP}{{0,30}}\bоб(?:ход\w*|ойти|ойд\w*)\b"),
                r"\bbypass(?:es|ed|ing)?\s+(?:of\s+)?(?:(?:the|an?|its|all|any|every|existing|server|client|side|venue|tenant|role|user|admin|manager|session|route|level|required)[\s-]+){0,3}(?:auth\b|authenticat|authoriz|permission|access[- ]control|role check|rbac|login|2fa|totp|ownership)".into(),
                r"\b(?:auth(?:entication|orization)?|permissions?|access[- ]control|role|rbac|login|2fa|totp|ownership)(?:\s+(?:checks?|gates?|guards?|middleware|validation|verification|enforcement))?\s+(?:(?:can|could|may|is|are|be|being|easily)\s+){0,3}bypass(?:ed|able)?\b".into(),
            ])),
        ]
    })
}

/// Заголовок говорит обратное: «недоступна» отсекает граница слова, «не доступна», «is not
/// reachable», «cannot be bypassed» — это. «Should not be reachable» — описание дыры, не отрицание.
fn says_closed(title: &str) -> bool {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| compile(&[
        r"\bне\s+(?:доступ(?:ен|на|но|ны)|открыт\w*|отда[её]тся|отдаются|публич\w*|прин\w*|проход\w*|обход\w*|обойти)\b".into(),
        r"(?:\b(?:not|never|no longer|cannot be|can not be)|n't(?:\s+be)?)\s+(?:open|exposed|reachable|accessible|served|public(?:ly)?|available|accept\w*|allow\w*|pass(?:es)?|bypass\w*)\b".into(),
    ]))
    .iter()
    .any(|re| re.is_match(title))
}

/// Части заголовка, у каждой своё отрицание: «не принимает пустой пароль, но принимает любой пароль».
fn clauses(title: &str) -> impl Iterator<Item = &str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)[;,]\s+|\s[—–-]\s|\s(?:but|yet|но|зато)\s").expect("разделитель частей"))
        .split(title)
}

/// Правило, под которое попадает заголовок находки; None — обычное замечание.
pub fn access_rule(title: &str) -> Option<&'static str> {
    // По частям — только при отрицании: без него фраза может идти и через запятую.
    if says_closed(title) {
        return clauses(title).filter(|c| !says_closed(c)).find_map(matching_rule);
    }
    matching_rule(title)
}

fn matching_rule(title: &str) -> Option<&'static str> {
    rules()
        .iter()
        .find(|(_, patterns)| patterns.iter().any(|re| re.is_match(title)))
        .map(|(rule, _)| *rule)
}

/// Тест или документация: описание входа там — не дыра в нём. Документация — по расширению, а не
/// по каталогу: `app/docs/route.ts` отдаёт страницы и может быть открыт.
fn is_test_or_docs(file: &str) -> bool {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| compile(&[
        r"(?:^|/)(?:tests?|specs?|e2e|__tests__|__mocks__|testdata|fixtures)/".into(),
        r"[._-](?:test|spec)\.\w+$".into(),
        r"(?:^|/)(?:test_[^/]*|conftest)\.py$".into(),
        r"(?-i:[a-z0-9]Tests?\.(?:java|kt|cs|swift|php))$".into(),
        r"\.(?:mdx?|rst|adoc|txt)$".into(),
    ]))
    .iter()
    .any(|re| re.is_match(file))
}

/// Какие находки поднять до major. Не поднимаются: prescan и blast-radius; пониженные жюри по
/// существу; находка о чужом файле (`outOfChunk` — модель его не видела); при `require_quote` — без
/// цитаты кода, иначе подъём обошёл бы правило «major без цитаты не принимается». Severity из
/// `block_on` тоже: такая находка блокирует сама, а поднятой нужен ещё `verified` — подъём ослабил бы
/// гейт. Кроме пониженной за отсутствие claims: её гейт уже не блокирует (RFC 23).
pub fn raise_access_findings(findings: &[Value], require_quote: bool, block_on: &[Value]) -> Vec<Raise> {
    let text = |f: &Value, key: &str| f.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let flag = |f: &Value, key: &str| js_truthy(f.get(key).unwrap_or(&Value::Null));
    findings
        .iter()
        .enumerate()
        .filter_map(|(index, f)| {
            let from = text(f, "severity");
            if !matches!(from.as_str(), "minor" | "nit")
                || flag(f, "prescan")
                || flag(f, "outOfChunk")
                || text(f, "source") == BLAST_FINDING_SOURCE
                || text(f, "refutationStatus") == "downgraded"
                || (block_on.iter().any(|b| b.as_str() == Some(from.as_str()))
                    && text(f, "refutationStatus") != "downgraded_no_claims")
                || (require_quote && text(f, "quote").trim().is_empty())
                || is_test_or_docs(&text(f, "file"))
            {
                return None;
            }
            access_rule(&text(f, "title")).map(|rule| Raise { index, rule, from })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn titles_of_the_class_match() {
        for (rule, title) in [
            // история Orakul: #624 и #661, ниже — они же и соседние формулировки по-английски
            ("any_credential", "Пустой expected-хэш при verifyPassword может пройти на любой пароль"),
            ("open_access", "Каталог Storybook открыт в интернет без аутентификации"),
            ("any_credential", "Empty expected hash lets verifyPassword accept any password"),
            ("any_credential", "Any API key is accepted when the list is empty"),
            ("open_access", "Storybook catalogue is open to the internet without authentication"),
            ("open_access", "Admin page is reachable without login"),
            ("open_access", "Unauthenticated users can read invoices"),
            ("open_access", "Endpoint allows unauthenticated access to invoices"),
            ("open_access", "Анонимный пользователь может прочитать счета"),
            ("bypass", "Role check can be bypassed via the discount endpoint"),
            ("bypass", "Alias route bypasses authorization"),
            ("bypass", "Проверку прав можно обойти через старый маршрут"),
            ("bypass", "Обход аутентификации через пустой заголовок"),
            ("bypass", "Идемпотентный ответ по убранному чеку обходит venue-проверку"),
            ("bypass", "Authentication bypass via empty header"),
            ("any_credential", "Вебхук принимает любую подпись"),
            ("any_credential", "Любая подпись проходит проверку"),
            ("any_credential", "Webhook accepts any signature"),
            ("open_access", "Storybook is open at storybook.example.com without authentication"),
            ("open_access", "Storybook открыт на storybook.example.com без аутентификации"),
            ("open_access", "Admin route should not be reachable without auth"),
            ("open_access", "Metrics endpoint is public and requires no login"),
            ("open_access", "Anonymous users can read invoices"),
            ("open_access", "Unauthorized clients can delete orders"),
            ("open_access", "Endpoint allows anonymous access to invoices"),
            ("open_access", "Invoices are accessible to unauthenticated users"),
            ("open_access", "Admin API is reachable without authentication token"),
            // отрицание в одной части не закрывает другую
            ("any_credential", "Check does not accept empty passwords, but accepts any password when the header is missing"),
            ("any_credential", "Проверка не принимает пустой пароль, но принимает любой пароль при битом хэше"),
            ("open_access", "Admin page is not reachable from the menu; the API is open without authentication"),
        ] {
            assert_eq!(access_rule(title), Some(rule), "{title}");
        }
    }

    #[test]
    fn ordinary_access_remarks_do_not_match() {
        for title in [
            "Password is logged in plain text",
            "Пароль пишется в лог",
            "Token refresh race on 401",
            "Test does not check the role of the user",
            "Нет теста на роль кассира",
            "Public menu route has no asyncHandler",
            "Any status except 403 counts as open access",
            "Unauthenticated requests return 500 instead of 401",
            "Unauthenticated users cannot see the error text",
            "Функция принимает любой ключ объекта без проверки типа",
            "Обработчик принимает любой код ответа за успех",
            "Config parser accepts any key",
            "Функция доступна без входных данных",
            "Роль читается из БД на каждый запрос",
            "Порог длины пароля захардкожен",
            "Обход дерева категорий рекурсивный",
            // доступ закрыт, а не открыт
            "Страница помощи недоступна без авторизации",
            "Страница помощи не доступна без авторизации",
            "Help page is not reachable without login",
            "Help page is no longer accessible without authentication",
            "Role check cannot be bypassed, comment is stale",
            "Проверка не принимает любой пароль, комментарий устарел",
            // те же слова о другом
            "Анонимная функция получает устаревшее значение state",
            "Анонимный пользователь видит пустой экран",
            "Modal stays open when no token is returned",
            "Connection stays open without token refresh",
            "Обход проверки правил линтера",
            "Проверка доступности хоста обходится без таймаута",
            "Validation accepts any password length",
            "Theme parser accepts any design token",
            "Unauthenticated requests may return 500",
            "Cache bypass on login page",
            "Login page bypasses the cache",
            "Role lookup is bypassed by the cache",
        ] {
            assert_eq!(access_rule(title), None, "{title}");
        }
    }

    #[test]
    fn raise_respects_who_already_judged_the_finding() {
        let f = |extra: Value| {
            let mut v = json!({"file": "server/util/password.ts", "line": 3, "severity": "minor",
                "title": "verifyPassword accepts any password"});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            v
        };
        let raised = |extra: Value, quote: bool| !raise_access_findings(&[f(extra)], quote, &[]).is_empty();
        assert!(raised(json!({}), false));
        assert!(raised(json!({"severity": "nit"}), false));
        assert!(raised(json!({"refutationStatus": "downgraded_no_claims"}), false), "жюри не высказалось");
        assert!(raised(json!({"refutationStatus": "verified"}), false));
        assert!(raised(json!({"quote": "return true"}), true));
        assert!(raised(json!({"file": "app/docs/route.ts"}), false), "каталог docs с кодом");
        assert!(raised(json!({"file": "src/latest.ts"}), false));
        for skip in [
            json!({"severity": "major"}),
            json!({"severity": "critical"}),
            json!({"refutationStatus": "downgraded"}),
            json!({"prescan": true}),
            json!({"outOfChunk": true}),
            json!({"source": "blast-radius"}),
            json!({"file": "tests/password.test.ts"}),
            json!({"file": "docs/auth.md"}),
            json!({"file": "internal/auth/password_test.go"}),
            json!({"file": "app/test_password.py"}),
            json!({"file": "src/__mocks__/verifier.ts"}),
            json!({"file": "src/PasswordTest.java"}),
        ] {
            assert!(!raised(skip.clone(), false), "{skip}");
        }
        assert!(!raised(json!({}), true), "major без цитаты при require_quote не принимается");
        let tiers = [json!("major"), json!("minor")];
        let count = |extra: Value| raise_access_findings(&[f(extra)], false, &tiers).len();
        assert_eq!(count(json!({})), 0, "minor блокирует сам — подъём потребовал бы ещё и verified");
        assert_eq!(count(json!({"severity": "nit"})), 1);
        assert_eq!(count(json!({"refutationStatus": "downgraded_no_claims"})), 1);
        assert_eq!(
            raise_access_findings(&[json!({"severity": "minor", "title": "typo"}), f(json!({"severity": "nit"}))], false, &[]),
            [Raise { index: 1, rule: "any_credential", from: "nit".into() }]
        );
    }
}
