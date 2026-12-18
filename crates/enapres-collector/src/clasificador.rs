//! Clasificador temático (Inseguridad P424, Servicios Básicos y Menciones ENAPRES),
//! canonicalización de URLs, inferencia de departamento y clustering Jaccard.
//! Replica fielmente `BUSQUEDA_WEB/webapp/monitoreo/src/noticias_clasificar.py` y `filtro.py`.

use crate::config::{TaxonomiaArea, TaxonomiaEnapres};
use chrono::NaiveDate;
use enapres_domain::{inferir_departamento, norm_es, tokens_titulo, DIAS_ECO, UMBRAL_JACCARD};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::Url;

pub const TIPO_NOTICIAS: &str = "Noticias/reportes";
pub const TIPO_REDES: &str = "Redes sociales";

pub const REDES_HOSTS: &[&str] = &[
    "facebook.com",
    "fb.com",
    "instagram.com",
    "x.com",
    "twitter.com",
    "tiktok.com",
    "youtube.com",
    "youtu.be",
    "t.me",
    "telegram.me",
    "whatsapp.com",
    "threads.net",
];

const PERCEPCION: &[&str] = &[
    "percepcion de inseguridad",
    "sensacion de inseguridad",
    "miedo a ser victima",
    "miedo a la delincuencia",
    "se siente inseguro",
    "caminar solo de noche",
    "caminar de noche por su barrio",
    "encuesta de victimizacion",
    "indice de inseguridad",
];

const PREFIJOS_INTENTO: &[&str] = &[
    "intento de",
    "intentos de",
    "tentativa de",
    "tentativas de",
    "intencion de",
];

/// Taxonomía P424 ENAPRES (hechos consumados de inseguridad ciudadana).
pub const INSEGURIDAD: &[(&str, &[&str])] = &[
    (
        "Extorsión",
        &[
            "extorsion telefonica",
            "extorsion virtual",
            "carta de extorsion",
            "cobro de cupo",
            "cobran cupo",
            "cobrar cupo",
            "gota a gota",
            "vacuna criminal",
            "extorsionador",
            "extorsionaron",
            "extorsionar",
            "extorsion",
        ],
    ),
    (
        "Secuestro",
        &[
            "secuestro al paso",
            "secuestro express",
            "secuestro de un",
            "secuestro de una",
            "secuestro del",
            "secuestraron",
            "secuestrado",
            "secuestrada",
            "plagio de persona",
            "levanton",
            "secuestro",
        ],
    ),
    (
        "Homicidio / sicariato",
        &[
            "ajuste de cuentas",
            "sicariato",
            "sicario",
            "feminicidio",
            "asesinaron",
            "asesinado",
            "asesinada",
            "asesinato",
            "homicidio",
            "masacre",
            "acribillado",
            "acribillaron",
        ],
    ),
    (
        "Estafa",
        &[
            "estafa telefonica",
            "estafa virtual",
            "estafa piramidal",
            "estafaron",
            "estafado",
            "estafador",
            "estafa",
        ],
    ),
    (
        "Fraude bancario",
        &[
            "fraude bancario",
            "clonacion de tarjeta",
            "clonaron tarjeta",
            "phishing bancario",
            "suplantacion bancaria",
        ],
    ),
    (
        "Suplantación de identidad",
        &[
            "suplantacion de identidad",
            "robo de identidad",
            "clonacion de dni",
        ],
    ),
    ("Ciberacoso", &["ciberacoso", "acoso virtual", "grooming"]),
    (
        "Delito informático",
        &[
            "delito informatico",
            "delitos informaticos",
            "ciberataque",
            "ransomware",
            "hackeo de cuenta",
            "phishing",
        ],
    ),
    (
        "Robo de vehículo",
        &[
            "robo de vehiculo",
            "robo de auto",
            "robo de camioneta",
            "robo de un auto",
            "robo de una camioneta",
            "robaron el auto",
            "robaron la camioneta",
            "huayco de autos",
        ],
    ),
    (
        "Robo de autopartes",
        &[
            "robo de autopartes",
            "robo de llantas",
            "robo de aros",
            "robaron las llantas",
        ],
    ),
    (
        "Robo de motocicleta/mototaxi",
        &[
            "robo de motocicleta",
            "robo de mototaxi",
            "robo de moto",
            "robaron la moto",
            "robaron una moto",
        ],
    ),
    (
        "Robo de bicicleta",
        &["robo de bicicleta", "robaron la bicicleta"],
    ),
    (
        "Robo de dinero, cartera, celular",
        &[
            "robo de celular",
            "robo del celular",
            "robo de cartera",
            "robo de dinero",
            "robo al paso",
            "carterista",
            "lanzero",
            "robaron el celular",
            "robaron su celular",
            "hurto de celular",
        ],
    ),
    (
        "Robo de negocio",
        &[
            "robo de negocio",
            "robo a negocio",
            "asaltaron el negocio",
            "asaltaron una tienda",
            "asaltaron el grifo",
            "robo a grifo",
        ],
    ),
    (
        "Robo en la vivienda",
        &[
            "robo en la vivienda",
            "robo a vivienda",
            "robo en casa",
            "robo a casa",
            "asalto a vivienda",
            "entraron a la casa",
            "marcado de vivienda",
            "marcaje de vivienda",
        ],
    ),
    (
        "Amenazas e intimidaciones",
        &[
            "amenazas de muerte",
            "amenaza de muerte",
            "amenazas e intimidaciones",
            "intimidaciones",
            "amenazo de muerte",
        ],
    ),
    (
        "Maltrato físico y/o psicológico",
        &[
            "maltrato fisico",
            "maltrato psicologico",
            "violencia familiar",
            "violencia contra la mujer",
        ],
    ),
    (
        "Ofensas sexuales",
        &[
            "ofensas sexuales",
            "acoso sexual",
            "abuso sexual",
            "violacion sexual",
            "violacion a una",
            "tocamiento indebido",
        ],
    ),
    (
        "Asalto a mano armada",
        &[
            "asalto a mano armada",
            "robo a mano armada",
            "mano armada",
            "asaltaron",
            "asalto armado",
        ],
    ),
];

pub const ANCLAS_INSEG: &[(&str, &[&str])] = &[
    ("Extorsión", &["cupo", "vacuna criminal"]),
    (
        "Homicidio / sicariato",
        &["balacera", "arma de fuego", "disparos", "disparo", "acribillar"],
    ),
    ("Asalto a mano armada", &["los pulpos", "la jauria"]),
];

pub const SERVICIOS: &[(&str, &[&str])] = &[
    (
        "Agua por red pública",
        &[
            "corte de agua",
            "cortes de agua",
            "sin agua potable",
            "sin agua",
            "desabastecimiento de agua",
            "falta de agua",
            "racionamiento de agua",
            "no hay agua",
            "agua potable",
            "sedapal",
            "sedalib",
            "sedacusco",
            "sedapar",
            "eps ",
            "cisternas de agua",
            "red de agua",
            "servicio de agua",
            "acceso al agua",
            "acceso a agua",
            "agua y saneamiento",
            "cobertura de agua",
            "indicador de agua",
            "indicadores de agua",
        ],
    ),
    (
        "Alcantarillado",
        &[
            "colapso de desague",
            "desborde de desague",
            "red de desague",
            "alcantarillado",
            "aniego",
            "desague",
            "desagues",
            "disposicion sanitaria",
            "saneamiento basico",
            "saneamiento rural",
            "saneamiento urbano",
            "cobertura de saneamiento",
            "indicador de saneamiento",
        ],
    ),
    (
        "Energía eléctrica",
        &[
            "corte de luz",
            "cortes de luz",
            "corte electrico",
            "sin energia electrica",
            "sin luz",
            "apagon",
            "apagones",
            "hidrandina",
            "electrocentro",
            "electro oriente",
            "electro sur",
            "electroperu",
            "enel",
            "seal",
            "luz del sur",
            "electrificacion",
            "alumbrado electrico",
            "servicio electrico",
            "acceso a electricidad",
            "cobertura electrica",
            "indicador de electricidad",
        ],
    ),
    (
        "Residuos sólidos",
        &[
            "recoleccion de basura",
            "recoleccion domiciliaria",
            "no recogen la basura",
            "relleno sanitario",
            "residuos solidos",
            "camion de basura",
            "botadero",
            "basura en las calles",
            "cobertura de residuos",
            "indicador de residuos",
        ],
    ),
    (
        "Indicadores de servicios",
        &[
            "indicadores de servicios basicos",
            "indicador de servicios basicos",
            "acceso a los servicios basicos",
            "acceso a servicios basicos",
            "cobertura de servicios basicos",
            "indicadores de acceso",
            "indicador de acceso",
        ],
    ),
];

const MARCA_INDICADOR: &[&str] = &[
    "indicador",
    "indicadores",
    "indice de progreso social",
    "indice de progreso",
    "progreso social",
    "puntaje",
];

const SERVICIO_EN_INDICADOR: &[(&str, &[&str])] = &[
    (
        "Agua por red pública",
        &["agua", "saneamiento", "sedapal", "sedalib"],
    ),
    ("Alcantarillado", &["alcantarillado", "desague", "saneamiento"]),
    (
        "Energía eléctrica",
        &["electricidad", "electrico", "energia electrica", "alumbrado"],
    ),
    ("Residuos sólidos", &["residuos", "basura", "relleno sanitario"]),
];

const EXCLUSION_INSEG: &[&str] = &[
    "liga 1",
    "partido de futbol",
    "videojuego",
    "receta",
    "encuesta electoral",
    "intencion de voto",
    "enalapril",
    "comprimido",
];

const EXCLUSION_SERV: &[&str] = &[
    "luz verde",
    "agua de coco",
    "agua de mar",
    "luz de esperanza",
    "encuesta electoral",
    "intencion de voto",
    "enapres",
    "encuesta nacional de programas presupuestales",
    "saneamiento fisico legal",
    "saneamiento fisico-legal",
    "saneamiento predial",
    "saneamiento de titulos",
];

/// Pistas geográficas (ordenadas con términos compuestos primero) para inferir departamento.
const PISTAS_GEOGRAFICAS: &[&str] = &[
    "madre de dios",
    "la libertad",
    "san martin",
    "huancavelica",
    "lambayeque",
    "apurimac",
    "arequipa",
    "ayacucho",
    "cajamarca",
    "amazonas",
    "moquegua",
    "chimbote",
    "chiclayo",
    "huancayo",
    "trujillo",
    "pucallpa",
    "huanuco",
    "iquitos",
    "juliaca",
    "ucayali",
    "ancash",
    "callao",
    "tumbes",
    "loreto",
    "cusco",
    "cuzco",
    "junin",
    "pasco",
    "piura",
    "tacna",
    "puno",
    "ica",
    // Distritos y referencias de Lima
    "san juan de lurigancho",
    "villa el salvador",
    "villa maria del triunfo",
    "san martin de porres",
    "miraflores",
    "san isidro",
    "surquillo",
    "la victoria",
    "ate vitarte",
    "chorrillos",
    "carabayllo",
    "puente piedra",
    "los olivos",
    "independencia",
    "comas",
    "rimac",
    "sedapal",
    "lima",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotaEntrada {
    pub titulo: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub fuente: String,
    #[serde(default)]
    pub fecha_pub: String,
    #[serde(default)]
    pub area: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotaClasificada {
    pub titulo: String,
    pub snippet: String,
    pub url: String,
    pub fuente: String,
    pub tipo_fuente: String,
    pub fecha_pub: String,
    pub area: String,
    pub score: u32,
    pub temas: Vec<String>,
    pub departamento: String,
    pub alerta: String,
    pub clave_dedup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterNoticias {
    pub cluster_id: usize,
    pub area: String,
    pub representante: NotaClasificada,
    pub departamento: String,
    pub ecos: Vec<NotaClasificada>,
    pub total: usize,
}

/// Determina si una fuente/URL corresponde a redes sociales o noticias/reportes.
pub fn tipo_fuente(fuente: &str, url: &str) -> &'static str {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default();
    let texto = format!(
        "{} {} {}",
        fuente.to_ascii_lowercase(),
        url.to_ascii_lowercase(),
        host
    );
    if REDES_HOSTS.iter().any(|h| texto.contains(h)) {
        TIPO_REDES
    } else {
        TIPO_NOTICIAS
    }
}

/// Canonicaliza URLs:
/// - Desenvuelve enlaces de seguimiento de Bing News (`bing.com/news/apiclick.aspx?...&url=<dest>`).
/// - Elimina parámetros de rastreo (`utm_*`, `fbclid`, `gclid`, `oc`, `mc_cid`, `mc_eid`, `ref`).
/// - Normaliza esquema y host a minúsculas y recorta slash final (excepto raíz).
pub fn canonicalizar_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let unwrapped = unwrap_bing_news(trimmed);
    let Ok(mut parsed) = Url::parse(&unwrapped) else {
        return unwrapped;
    };

    let filtered_pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let kl = k.to_ascii_lowercase();
            !(kl.starts_with("utm_")
                || matches!(
                    kl.as_str(),
                    "fbclid" | "gclid" | "oc" | "mc_cid" | "mc_eid" | "ref" | "spm"
                ))
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if filtered_pairs.is_empty() {
        parsed.set_query(None);
    } else {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in filtered_pairs {
            qp.append_pair(&k, &v);
        }
    }
    parsed.set_fragment(None);

    let mut out = parsed.to_string();
    if out.ends_with('/') && parsed.path().len() > 1 {
        out.pop();
    }
    out
}

fn unwrap_bing_news(raw: &str) -> String {
    if !raw.to_ascii_lowercase().contains("bing.com/news/apiclick.aspx") {
        return raw.to_string();
    }
    if let Ok(parsed) = Url::parse(raw) {
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("url") && !v.trim().is_empty() {
                return v.trim().to_string();
            }
        }
    }
    raw.to_string()
}

/// Clave de deduplicación anti-CBMi (réplica de `filtro.clave_dedup`).
pub fn clave_dedup(titulo: &str, fuente: &str, url: &str) -> String {
    let mut clean_t = titulo.trim();
    for sep in [" - ", " – ", " | "] {
        if let Some(pos) = clean_t.rfind(sep) {
            let tail = clean_t[pos + sep.len()..].trim().to_ascii_lowercase();
            if matches!(
                tail.as_str(),
                "x.com" | "instagram.com" | "facebook.com" | "tiktok" | "youtube"
            ) {
                clean_t = &clean_t[..pos];
            }
        }
    }
    let nt = norm_es(clean_t);
    let prefix: String = nt.chars().take(110).collect();
    let nf = norm_es(fuente.trim());
    let clave = format!("{prefix}|{nf}").trim_matches('|').to_string();
    if clave.is_empty() {
        norm_es(&canonicalizar_url(url))
    } else {
        clave
    }
}

fn build_blob(titulo: &str, snippet: &str, url: &str) -> String {
    let path = Url::parse(url)
        .map(|u| u.path().replace(['-', '/'], " "))
        .unwrap_or_else(|_| url.to_string());
    norm_es(&format!("{titulo} {snippet} {path}"))
}

fn es_alnum_ascii(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn posiciones(blob: &str, termino: &str) -> Vec<usize> {
    let t = termino.trim();
    if t.is_empty() {
        return Vec::new();
    }
    let necesita_frontera = !t.contains(' ') && t.len() < 6;
    let bytes = blob.as_bytes();
    let t_len = t.len();
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(rel) = blob[start..].find(t) {
        let pos = start + rel;
        let ok = if necesita_frontera {
            let left_ok = pos == 0 || !es_alnum_ascii(bytes[pos - 1]);
            let right_idx = pos + t_len;
            let right_ok = right_idx >= bytes.len() || !es_alnum_ascii(bytes[right_idx]);
            left_ok && right_ok
        } else {
            true
        };
        if ok {
            out.push(pos);
        }
        start = pos + 1;
        if start >= blob.len() {
            break;
        }
    }
    out
}

fn es_intento(blob: &str, pos: usize) -> bool {
    let begin = pos.saturating_sub(28);
    // Retrocede hasta frontera UTF-8 segura
    let mut safe_begin = begin;
    while safe_begin < pos && !blob.is_char_boundary(safe_begin) {
        safe_begin += 1;
    }
    let prev = blob[safe_begin..pos].trim_end();
    PREFIJOS_INTENTO.iter().any(|pref| {
        if let Some(rest) = prev.strip_suffix(pref) {
            rest.is_empty() || !rest.as_bytes()[rest.len() - 1].is_ascii_alphanumeric()
        } else {
            false
        }
    })
}

fn hits(blob: &str, terminos: &[&str], ignorar_intento: bool) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for &term in terminos {
        for pos in posiciones(blob, term) {
            if ignorar_intento && es_intento(blob, pos) {
                continue;
            }
            out.push((term.to_string(), pos));
        }
    }
    out
}

fn solo_percepcion(blob: &str) -> bool {
    PERCEPCION.iter().any(|p| blob.contains(p))
}

fn push_dedup(cats: &mut Vec<String>, label: &str) {
    if !cats.iter().any(|c| c == label) {
        cats.push(label.to_string());
    }
}

/// Clasifica una noticia en el área `"inseguridad"` o `"servicios"`.
/// Devuelve `Some((score, etiquetas))` o `None` si no pertenece al corpus.
pub fn clasificar_area(
    area: &str,
    titulo: &str,
    snippet: &str,
    url: &str,
    extra_tax: Option<&TaxonomiaArea>,
) -> Option<(u32, Vec<String>)> {
    let blob = build_blob(titulo, snippet, url);
    if blob.trim().is_empty() {
        return None;
    }
    match area {
        "inseguridad" => clasificar_inseguridad(&blob, extra_tax),
        "servicios" => clasificar_servicios(&blob, extra_tax),
        _ => None,
    }
}

fn clasificar_inseguridad(blob: &str, extra_tax: Option<&TaxonomiaArea>) -> Option<(u32, Vec<String>)> {
    if EXCLUSION_INSEG.iter().any(|e| blob.contains(e)) {
        return None;
    }
    let mut cats: Vec<String> = Vec::new();
    let mut score: u32 = 1;

    for &(etiqueta, terminos) in INSEGURIDAD {
        let h = hits(blob, terminos, true);
        if !h.is_empty() {
            push_dedup(&mut cats, etiqueta);
            score += if h[0].1 < 180 { 2 } else { 1 };
        }
    }

    if let Some(tax) = extra_tax {
        for (term, cat) in &tax.anclas {
            let h = hits(blob, &[term.as_str()], true);
            if !h.is_empty() && !cats.iter().any(|c| c == cat) {
                push_dedup(&mut cats, cat);
                score += if h[0].1 < 180 { 2 } else { 1 };
            }
        }
    }

    if cats.is_empty() {
        for &(etiqueta, terminos) in ANCLAS_INSEG {
            let h = hits(blob, terminos, true);
            if !h.is_empty() {
                push_dedup(&mut cats, etiqueta);
                score += 1;
            }
        }
    }

    if cats.is_empty() {
        return None;
    }

    if solo_percepcion(blob) && cats.iter().all(|c| c == "Asalto a mano armada") {
        return None;
    }

    Some((score, cats))
}

fn clasificar_servicios(blob: &str, extra_tax: Option<&TaxonomiaArea>) -> Option<(u32, Vec<String>)> {
    if EXCLUSION_SERV.iter().any(|e| blob.contains(e)) {
        return None;
    }
    let mut cats: Vec<String> = Vec::new();
    let mut score: u32 = 1;

    for &(etiqueta, terminos) in SERVICIOS {
        let h = hits(blob, terminos, false);
        if !h.is_empty() {
            push_dedup(&mut cats, etiqueta);
            score += if h[0].1 < 180 { 2 } else { 1 };
        }
    }

    if let Some(tax) = extra_tax {
        for (term, cat) in &tax.anclas {
            let h = hits(blob, &[term.as_str()], false);
            if !h.is_empty() && !cats.iter().any(|c| c == cat) {
                push_dedup(&mut cats, cat);
                score += if h[0].1 < 180 { 2 } else { 1 };
            }
        }
    }

    let tiene_marca_ind = MARCA_INDICADOR.iter().any(|m| !posiciones(blob, m).is_empty());
    if tiene_marca_ind {
        let mut extra: Vec<&str> = Vec::new();
        for &(etiqueta, terminos) in SERVICIO_EN_INDICADOR {
            if terminos.iter().any(|t| !posiciones(blob, t).is_empty()) {
                extra.push(etiqueta);
            }
        }
        if !extra.is_empty() {
            for etiqueta in extra {
                if !cats.iter().any(|c| c == etiqueta) {
                    cats.push(etiqueta.to_string());
                    score += 1;
                }
            }
            if !cats.iter().any(|c| c == "Indicadores de servicios") {
                cats.push("Indicadores de servicios".to_string());
                score += 1;
            }
        }
    }

    if cats.is_empty() {
        return None;
    }
    Some((score, cats))
}

/// Filtro de fármaco homónimo (`enalapril`, `comprimido`, `10 mg`).
pub fn es_farmaco(n_title: &str, n_desc: &str) -> bool {
    let blob = format!("{n_title} {n_desc}");
    let tiene_mg = blob
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|w| {
            w[0].chars().all(|c| c.is_ascii_digit())
                && !w[0].is_empty()
                && w[1].trim_matches(|c: char| !c.is_ascii_alphanumeric()) == "mg"
        })
        || blob.contains("5mg")
        || blob.contains("10mg")
        || blob.contains("20mg");
    if blob.contains("comprimido") || blob.contains("enalapril") || tiene_mg {
        if !blob.contains("inei") && !blob.contains("encuesta") {
            return true;
        }
    }
    false
}

/// Score de menciones directas ENAPRES usando `keywords/taxonomia.csv`.
pub fn score_enapres(
    titulo: &str,
    snippet: &str,
    tax: &TaxonomiaEnapres,
) -> Option<(u32, Vec<String>, String)> {
    let nt = norm_es(titulo);
    let nd = norm_es(snippet);
    if es_farmaco(&nt, &nd) {
        return None;
    }
    if !tax.anclas.iter().any(|a| nt.contains(a) || nd.contains(a)) {
        return None;
    }
    let mut cats = HashSet::new();
    let mut s = 1u32;
    for (t, c) in &tax.temas {
        if nt.contains(t) {
            s += 2;
            cats.insert(c.clone());
        } else if nd.contains(t) {
            s += 1;
            cats.insert(c.clone());
        }
    }
    let vetos: Vec<&str> = tax
        .exclusiones
        .iter()
        .filter(|e| nt.contains(e.as_str()) || nd.contains(e.as_str()))
        .map(String::as_str)
        .collect();
    if !vetos.is_empty() && cats.is_empty() {
        return None;
    }
    let mut cats_sorted: Vec<String> = cats.into_iter().collect();
    cats_sorted.sort();
    let alerta = alerta_titulo(&nt);
    let alerta_final = if !alerta.is_empty() {
        alerta.to_string()
    } else {
        vetos.join(";")
    };
    Some((s, cats_sorted, alerta_final))
}

pub fn alerta_titulo(n_title: &str) -> &'static str {
    if n_title.contains("encuesta nacional de hogares") && !n_title.contains("enapres") {
        return "posible-ENAHO";
    }
    if (n_title.contains("encuesta demografica") || n_title.contains("endes"))
        && !n_title.contains("enapres")
    {
        return "posible-ENDES";
    }
    ""
}

/// Infiere el departamento peruano más probable desde título, snippet y fuente,
/// delegando el mapeo canónico a `enapres_domain::inferir_departamento`.
pub fn inferir_departamento_texto(titulo: &str, snippet: &str, fuente: &str) -> String {
    for texto in [titulo, snippet, fuente] {
        let norm = norm_es(texto);
        for &pista in PISTAS_GEOGRAFICAS {
            if !posiciones(&norm, pista).is_empty() {
                return inferir_departamento(pista).to_string();
            }
        }
    }
    "Lima".to_string()
}

/// Similaridad de Jaccard sobre tokens normalizados de título (`enapres_domain::tokens_titulo`).
pub fn similitud_jaccard(titulo_a: &str, titulo_b: &str) -> f64 {
    let a = tokens_titulo(titulo_a);
    let b = tokens_titulo(titulo_b);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(&b).count();
    let union = a.union(&b).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

fn parse_fecha_iso(s: &str) -> Option<NaiveDate> {
    let trimmed = s.trim();
    if trimmed.len() >= 10 {
        NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d").ok()
    } else {
        None
    }
}

/// Agrupa noticias por similitud Jaccard dentro de una ventana temporal (default 14 días).
pub fn agrupar_jaccard(
    notas: &[NotaClasificada],
    umbral: f64,
    dias_ventana: i64,
) -> Vec<ClusterNoticias> {
    let mut clusters: Vec<(HashSet<String>, Option<NaiveDate>, ClusterNoticias)> = Vec::new();

    for nota in notas {
        let toks = tokens_titulo(&nota.titulo);
        let fecha = parse_fecha_iso(&nota.fecha_pub);
        let mut asignado = None;

        for (idx, (c_toks, c_fecha, cl)) in clusters.iter().enumerate() {
            if cl.area != nota.area {
                continue;
            }
            if let (Some(fa), Some(fb)) = (fecha, *c_fecha) {
                if (fa - fb).num_days().abs() > dias_ventana {
                    continue;
                }
            }
            if !toks.is_empty() && !c_toks.is_empty() {
                let inter = toks.intersection(c_toks).count();
                let union = toks.union(c_toks).count();
                if union > 0 && (inter as f64 / union as f64) >= umbral {
                    asignado = Some(idx);
                    break;
                }
            }
        }

        if let Some(idx) = asignado {
            let (_, _, cl) = &mut clusters[idx];
            cl.ecos.push(nota.clone());
            cl.total = 1 + cl.ecos.len();
        } else {
            let cid = clusters.len() + 1;
            let dep = nota.departamento.clone();
            let area = nota.area.clone();
            clusters.push((
                toks,
                fecha,
                ClusterNoticias {
                    cluster_id: cid,
                    area,
                    representante: nota.clone(),
                    departamento: dep,
                    ecos: Vec::new(),
                    total: 1,
                },
            ));
        }
    }

    clusters.into_iter().map(|(_, _, c)| c).collect()
}

/// Clasifica un lote de noticias con las taxonomías configuradas y agrupa por Jaccard.
pub fn clasificar_lote(
    entradas: &[NotaEntrada],
    area_forzada: Option<&str>,
    tax_enapres: &TaxonomiaEnapres,
    tax_inseg: &TaxonomiaArea,
    tax_serv: &TaxonomiaArea,
) -> (Vec<NotaClasificada>, Vec<ClusterNoticias>) {
    let mut clasificadas = Vec::new();
    let mut vistos = HashSet::new();

    for item in entradas {
        let url_canon = canonicalizar_url(&item.url);
        let clave = clave_dedup(&item.titulo, &item.fuente, &url_canon);
        if !vistos.insert(clave.clone()) {
            continue;
        }

        let area_obj = area_forzada
            .filter(|a| *a != "auto")
            .or(item.area.as_deref());

        let resultado = match area_obj {
            Some("inseguridad") => {
                clasificar_area("inseguridad", &item.titulo, &item.snippet, &url_canon, Some(tax_inseg))
                    .map(|(sc, t)| ("inseguridad".to_string(), sc, t, String::new()))
            }
            Some("servicios") => {
                clasificar_area("servicios", &item.titulo, &item.snippet, &url_canon, Some(tax_serv))
                    .map(|(sc, t)| ("servicios".to_string(), sc, t, String::new()))
            }
            Some("enapres") => score_enapres(&item.titulo, &item.snippet, tax_enapres)
                .map(|(sc, t, al)| ("enapres".to_string(), sc, t, al)),
            _ => {
                // Auto: prioriza mención ENAPRES, luego inseguridad, luego servicios
                if let Some((sc, t, al)) = score_enapres(&item.titulo, &item.snippet, tax_enapres) {
                    Some(("enapres".to_string(), sc, t, al))
                } else if let Some((sc, t)) = clasificar_area(
                    "inseguridad",
                    &item.titulo,
                    &item.snippet,
                    &url_canon,
                    Some(tax_inseg),
                ) {
                    Some(("inseguridad".to_string(), sc, t, String::new()))
                } else {
                    clasificar_area(
                        "servicios",
                        &item.titulo,
                        &item.snippet,
                        &url_canon,
                        Some(tax_serv),
                    )
                    .map(|(sc, t)| ("servicios".to_string(), sc, t, String::new()))
                }
            }
        };

        if let Some((area, score, temas, alerta)) = resultado {
            let depto = inferir_departamento_texto(&item.titulo, &item.snippet, &item.fuente);
            clasificadas.push(NotaClasificada {
                titulo: item.titulo.clone(),
                snippet: item.snippet.clone(),
                url: url_canon.clone(),
                fuente: item.fuente.clone(),
                tipo_fuente: tipo_fuente(&item.fuente, &url_canon).to_string(),
                fecha_pub: item.fecha_pub.clone(),
                area,
                score,
                temas,
                departamento: depto,
                alerta,
                clave_dedup: clave,
            });
        }
    }

    let clusters = agrupar_jaccard(&clasificadas, UMBRAL_JACCARD, DIAS_ECO);
    (clasificadas, clusters)
}
