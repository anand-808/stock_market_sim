//! The top bar's search box must never look like a sign-in username to a browser: Chrome pairs a text box with a
//! password box on the page (the daily token, Groww and Telegram secrets) and fills the saved email into it. The box
//! sits in a form of its own with no password box, and every secret box opts out of saved-login autofill.

const PAGE: &str = include_str!("../../../ui_static/index.html");

/// The tag that opens at `at` (from '<' to '>').
fn tag_at(at: usize) -> &'static str {
    let end = PAGE[at..].find('>').map(|i| at + i + 1).unwrap();
    &PAGE[at..end]
}

/// (start, end) of every <form>...</form> on the page.
fn forms() -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut from = 0;
    while let Some(i) = PAGE[from..].find("<form") {
        let start = from + i;
        let end = start + PAGE[start..].find("</form>").expect("an unclosed form");
        out.push((start, end));
        from = end;
    }
    out
}

fn inputs() -> Vec<(usize, &'static str)> {
    PAGE.match_indices("<input").map(|(i, _)| (i, tag_at(i))).collect()
}

#[test]
fn search_box_is_alone_in_its_form() {
    let at = PAGE.find("id=\"gs-input\"").expect("the search box");
    let (start, end) = forms().into_iter().find(|(s, e)| *s < at && at < *e).expect("the search box sits in a form");
    assert!(tag_at(start).contains("role=\"search\""));
    let inside: Vec<&str> = inputs().into_iter().filter(|(i, _)| start < *i && *i < end).map(|(_, t)| t).collect();
    assert_eq!(inside.len(), 1, "only the search box in its form: {inside:?}");
    let t = inside[0];
    assert!(t.contains("type=\"search\"") && t.contains("autocomplete=\"off\""), "{t}");
    for word in ["user", "email", "login"] {
        assert!(!t.to_lowercase().contains(&format!("name=\"{word}")), "a name that reads as a username: {t}");
    }
}

#[test]
fn every_secret_box_opts_out_of_saved_logins() {
    let secrets: Vec<&str> = inputs().into_iter().map(|(_, t)| t).filter(|t| t.contains("type=\"password\"")).collect();
    assert!(!secrets.is_empty());
    for t in secrets {
        assert!(t.contains("autocomplete=\"off\"") && t.contains("data-lpignore"), "{t}");
    }
}
