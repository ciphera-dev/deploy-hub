//! Texte lu dans un depot (fichier Compose, Dockerfile) et recopie dans un
//! message, un journal ou une reponse de l'API : les caracteres invisibles
//! ou bidirectionnels sont montres (`?`), jamais recopies tels quels. Une
//! seule liste pour l'agent (politique Compose, journal de build) et le plan
//! de controle (analyse de l'assistant « Nouveau projet »).

/// Caracteres de mise en forme invisibles : trait d'union conditionnel,
/// marques bidi, largeur nulle, separateurs de ligne et de paragraphe,
/// selecteurs de variante et etiquettes Unicode.
pub fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// `s` avec les caracteres de controle (retours a la ligne compris) et
/// invisibles remplaces par `?`, borne a `max` caracteres (`…` a la fin s'il
/// est coupe).
pub fn shown(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (n, c) in s.chars().enumerate() {
        if n == max {
            out.pop();
            out.push('…');
            return out;
        }
        out.push(if c.is_control() || invisible(c) {
            '?'
        } else {
            c
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invisible_and_control_characters_are_shown() {
        assert_eq!(shown("app\u{202E}gpj.exe", 64), "app?gpj.exe");
        assert_eq!(shown("a\nb\u{200B}c\u{E0041}", 64), "a?b?c?");
        assert_eq!(shown("ordinaire é", 64), "ordinaire é");
    }

    #[test]
    fn shown_is_bounded_in_characters() {
        assert_eq!(shown("abcdef", 4), "abc…");
        assert_eq!(shown("abcd", 4), "abcd");
        assert_eq!(shown("ééééé", 3).chars().count(), 3);
    }
}
