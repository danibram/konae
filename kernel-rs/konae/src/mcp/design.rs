use anyhow::{Result, ensure};
use serde_json::Value;

pub(super) fn project_template(args: &Value) -> Result<Value> {
    let all: Value = serde_json::from_str(include_str!("../project-templates.json"))?;
    let id = args["template"]
        .as_str()
        .or(all["default"].as_str())
        .unwrap_or_default();
    let mut template = all["templates"][id].clone();
    ensure!(template.is_object(), "Unknown template {id}.");
    if args.get("designSystem").is_none() && args.get("accent").is_none() {
        return Ok(template);
    }
    ensure!(
        args["sourcesTransferId"].is_null(),
        "Uploaded sources already include their styles. Choose the design in styles.css."
    );
    let name = args
        .get("designSystem")
        .map_or("neutral", |v| v.as_str().unwrap_or_default());
    let design = &all["designs"][name];
    ensure!(
        design.is_object(),
        "Choose a design system: neutral, refugio, linear or pasaje."
    );
    if name == "neutral" && args.get("accent").is_none() {
        return Ok(template);
    }
    let accent = args
        .get("accent")
        .unwrap_or(&design["accent"])
        .as_str()
        .unwrap_or_default();
    let text = foreground(accent)?;
    let rules = all["accentRules"]
        .as_str()
        .unwrap()
        .replace("ACCENT", accent)
        .replace("FOREGROUND", text)
        .replace("SHADE", if text == "#000" { "#fff" } else { "#000" });
    let base = template["files"]["styles.css"].as_str().unwrap();
    let base = base
        .strip_prefix("/* Konae design: neutral */\n")
        .unwrap_or(base);
    let css = design["css"].as_str().unwrap();
    let overrides = if name == "refugio" && args.get("accent").is_none() {
        String::new()
    } else {
        format!("{rules}\n")
    };
    template["files"]["styles.css"] = Value::String(format!(
        "/* Konae design: {name} {accent} */\n{base}\n{css}\n{overrides}"
    ));
    Ok(template)
}

// Same relative luminance crossover for black and white as templates/design.ts.
fn foreground(hex: &str) -> Result<&'static str> {
    ensure!(
        hex.len() == 7
            && hex.starts_with('#')
            && hex.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit),
        "Accent must be a color in #RRGGBB format."
    );
    let channel = |i| {
        let n = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.0;
        if n <= 0.04045 {
            n / 12.92
        } else {
            ((n + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
    Ok(if luminance > 0.179128784747792 {
        "#000"
    } else {
        "#fff"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn design_guide_creates_a_portable_template() {
        let guide = crate::guide::topic("design").unwrap();
        let args = &guide["create"]["arguments"];
        let project = project_template(args).unwrap();
        let css = project["files"]["styles.css"].as_str().unwrap();
        assert!(css.starts_with("/* Konae design: linear #146c60 */"));
        assert!(css.contains("--ds-on-accent: #fff;"));
        assert_eq!(
            project["files"]["actions.json"],
            project_template(&json!({"template":"form"})).unwrap()["files"]["actions.json"]
        );
        for choice in guide["choices"].as_array().unwrap() {
            let app = project_template(&json!({"designSystem":choice["designSystem"]})).unwrap();
            assert!(
                app["files"]["styles.css"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!(
                        "/* Konae design: {} ",
                        choice["designSystem"].as_str().unwrap()
                    ))
            );
        }
    }

    #[test]
    fn validates_design_before_creation() {
        assert_eq!(foreground("#ff5326").unwrap(), "#000");
        assert_eq!(foreground("#5e56cf").unwrap(), "#fff");
        for bad in [
            json!({"designSystem":"bad"}),
            json!({"accent":"#ff0;{}"}),
            json!({"accent":false}),
            json!({"accent":"#ffffff","sourcesTransferId":"x"}),
        ] {
            assert!(project_template(&bad).is_err());
        }
    }
}
