//! Como reconhecer uma impressora Bematech por nome, modelo ou USB.

/// Reconhece a marca ou um dos modelos `MP-xxxx`. O hífen é exigido porque Ricoh e Canon têm
/// modelos como "MP 4000" e "MP280".
pub fn is_bematech_name(text: &str) -> bool {
    const MODELS: [&str; 9] = [
        "mp-20", "mp-25", "mp-100", "mp-2100", "mp-2500", "mp-2800", "mp-4000", "mp-4200",
        "mp-5100",
    ];
    let text = text.to_lowercase();
    let is_model = |model: &str| {
        text.match_indices(model).any(|(start, _)| {
            !text[start + model.len()..].starts_with(|next: char| next.is_ascii_digit())
        })
    };
    text.contains("bematech") || MODELS.into_iter().any(is_model)
}

/// Número do modelo: `4200` em "MP-4200 TH".
pub fn model_number(text: &str) -> Option<String> {
    let text = text.to_uppercase();
    let (_, rest) = text.split_once("MP-")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// Reconhece o código de fabricante USB da Bematech.
pub fn is_bematech_usb(id: &str) -> bool {
    id.to_uppercase().contains("VID_0B1B")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_bematech_names() {
        for name in [
            "Bematech MP-4200 TH",
            "MP-4200 TH",
            "MP-100S TH",
            "Caixa (mp-2800 th)",
        ] {
            assert!(is_bematech_name(name), "{name}");
        }
        for name in ["RICOH MP 4000", "Canon MP280", "EPSON TM-T20", "XMP-2001"] {
            assert!(!is_bematech_name(name), "{name}");
        }
    }
}
