//! The config example in the project README must load and validate. It used to
//! be neither: required fields were missing and risk limits were written as
//! fractions where the config takes percents.

#[test]
fn readme_config_example_is_valid() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md"))
        .expect("README.md is readable");

    let heading = "### Структура config/account.json";
    let section = readme
        .find(heading)
        .unwrap_or_else(|| panic!("README has no '{heading}' section"));
    let fence = "```json\n";
    let start = readme[section..]
        .find(fence)
        .unwrap_or_else(|| panic!("no json block after '{heading}'"))
        + section
        + fence.len();
    let end = readme[start..]
        .find("```")
        .unwrap_or_else(|| panic!("json block after '{heading}' is not closed"))
        + start;

    let config: mb_config::TradingConfig =
        serde_json::from_str(&readme[start..end]).expect("README example parses");
    config.validate().expect("README example passes validation");
}
