//! Dominio compartido del Portal Unificado ENAPRES.
//! Reglas de indicadores, frecuencias, catálogo y Radar Web.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const FRECUENCIAS_ORDEN: &[(&str, &str)] = &[
    ("ANUAL", "Anual"),
    ("SEMESTRE_MOVIL", "Semestre móvil"),
    ("ANIO_MOVIL", "Año móvil"),
];

pub const GRUPOS_GEO: &[(&str, &[&str])] = &[
    ("Nacional y área", &["NACIONAL", "DOMINIO_URBANO", "AREA", "CATEGORIA"]),
    ("Región natural", &["REGION_NATURAL"]),
    ("Departamento", &["DEPARTAMENTO"]),
    ("Ciudad", &["CIUDAD"]),
];

pub const NIVELES_GEO: &[&str] = &[
    "NACIONAL",
    "DOMINIO_URBANO",
    "AREA",
    "CATEGORIA",
    "REGION_NATURAL",
    "DEPARTAMENTO",
    "CIUDAD",
];

pub const PRINCIPALES: &[&str] = &["Nacional", "Nacional urbano", "Urbano", "Rural"];
pub const PRINCIPALES_URBANOS: &[&str] = &["Nacional urbano", "Urbano", "Principales ciudades"];

pub const UMBRAL_JACCARD: f64 = 0.5;
pub const DIAS_ECO: i64 = 14;

pub const STOPWORDS_ES: &[&str] = &[
    "para", "como", "pero", "sobre", "entre", "desde", "hasta", "tras", "ante", "bajo", "segun",
    "durante", "mediante", "este", "esta", "estos", "estas", "ese", "esa", "esos", "esas",
    "aquel", "cual", "cuales", "quien", "quienes", "donde", "cuando", "porque", "aunque",
    "tambien", "solo", "mas", "menos", "muy", "todo", "toda", "todos", "todas", "otro", "otra",
    "otros", "otras", "peru", "lima", "hoy", "ayer", "video", "fotos", "noticia", "noticias",
    "ultimo", "ultima", "minuto",
];

/// Normaliza texto español a ASCII minúsculas sin tildes (NFD simplificado para español).
pub fn norm_es(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
            'É' | 'È' | 'Ê' | 'Ë' | 'é' | 'è' | 'ê' | 'ë' => 'e',
            'Í' | 'Ì' | 'Î' | 'Ï' | 'í' | 'ì' | 'î' | 'ï' => 'i',
            'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'Ú' | 'Ù' | 'Û' | 'Ü' | 'ú' | 'ù' | 'û' | 'ü' => 'u',
            'Ñ' | 'ñ' => 'n',
            'Ç' | 'ç' => 'c',
            c => c.to_ascii_lowercase(),
        };
        out.push(mapped);
    }
    out
}

/// Quita sufijo de medio (" - El Comercio", " | RPP") y tokeniza para similitud Jaccard.
pub fn tokens_titulo(titulo: &str) -> HashSet<String> {
    let stripped = strip_media_suffix(titulo);
    let norm = norm_es(stripped);
    let mut out = HashSet::new();
    let mut cur = String::new();
    for ch in norm.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.len() > 3 && !STOPWORDS_ES.contains(&cur.as_str()) {
                out.insert(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() > 3 && !STOPWORDS_ES.contains(&cur.as_str()) {
        out.insert(cur);
    }
    out
}

fn strip_media_suffix(s: &str) -> &str {
    for sep in [" - ", " – ", " | "] {
        if let Some(pos) = s.rfind(sep) {
            let tail = &s[pos + sep.len()..];
            let tail_chars = tail.chars().count();
            if (2..=40).contains(&tail_chars)
                && !tail.contains('-')
                && !tail.contains('–')
                && !tail.contains('|')
            {
                return &s[..pos];
            }
        }
    }
    s
}

/// Mapea ciudad/distrito/departamento a nombre canónico de departamento peruano.
pub fn inferir_departamento(nombre: &str) -> &'static str {
    let n = norm_es(nombre.trim());
    match n.as_str() {
        "trujillo" | "la libertad" => "La Libertad",
        "chiclayo" | "lambayeque" => "Lambayeque",
        "iquitos" | "loreto" => "Loreto",
        "huancayo" | "junin" => "Junín",
        "pucallpa" | "ucayali" => "Ucayali",
        "chimbote" | "ancash" => "Áncash",
        "juliaca" | "puno" => "Puno",
        "apurimac" => "Apurímac",
        "cuzco" | "cusco" => "Cusco",
        "huanuco" => "Huánuco",
        "san martin" => "San Martín",
        "amazonas" => "Amazonas",
        "arequipa" => "Arequipa",
        "ayacucho" => "Ayacucho",
        "cajamarca" => "Cajamarca",
        "callao" => "Callao",
        "huancavelica" => "Huancavelica",
        "ica" => "Ica",
        "madre de dios" => "Madre de Dios",
        "moquegua" => "Moquegua",
        "pasco" => "Pasco",
        "piura" => "Piura",
        "tacna" => "Tacna",
        "tumbes" => "Tumbes",
        _ => "Lima",
    }
}

/// Extrae códigos de variable ENAPRES (ej. "P424", "P195_1") desde `vars_microdato_2026`.
pub fn extraer_codigos_vars(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_uppercase());
        } else if !cur.is_empty() {
            if es_codigo_var(&cur) && !out.contains(&cur) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if !cur.is_empty() && es_codigo_var(&cur) && !out.contains(&cur) {
        out.push(cur);
    }
    out
}

fn es_codigo_var(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0] == b'P' && b[1].is_ascii_digit()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotaClusterInput {
    pub titulo: String,
    pub fecha_pub: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItem {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub route: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XlsxHojaSpec {
    pub nombre: String,
    pub titulo: String,
    pub cabeceras: Vec<String>,
    pub filas: Vec<Vec<serde_json::Value>>,
    pub pies: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XlsxLibroSpec {
    pub hojas: Vec<XlsxHojaSpec>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_norm_es_y_tokens() {
        let t = tokens_titulo("Policía captura banda de extorsión en Trujillo - El Comercio");
        assert!(t.contains("policia"));
        assert!(t.contains("extorsion"));
        assert!(t.contains("trujillo"));
        assert!(!t.contains("comercio"));
    }

    #[test]
    fn test_inferir_departamento() {
        assert_eq!(inferir_departamento("Trujillo"), "La Libertad");
        assert_eq!(inferir_departamento("Comas"), "Lima");
        assert_eq!(inferir_departamento("Áncash"), "Áncash");
    }

    #[test]
    fn test_extraer_codigos_vars() {
        assert_eq!(
            extraer_codigos_vars("P195_1-P195_11; P196"),
            vec!["P195_1", "P195_11", "P196"]
        );
    }
}
