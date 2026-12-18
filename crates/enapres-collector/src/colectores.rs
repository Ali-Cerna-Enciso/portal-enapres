//! Colectores asíncronos (RSS/Atom, Google News RSS, Gob.pe INEI, OpenAlex, Oficial)
//! y parser XML puro en Rust (`quick-xml`) sin dependencias OpenSSL del sistema.

use crate::clasificador::{
    canonicalizar_url, clasificar_area, clave_dedup, inferir_departamento_texto, score_enapres,
    tipo_fuente,
};
use crate::config::MonitoreoConfig;
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use enapres_domain::norm_es;
use quick_xml::events::Event;
use quick_xml::Reader;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemCrudo {
    pub titulo: String,
    pub url: String,
    pub fecha_pub: String,
    pub snippet: String,
    pub fuente: String,
    pub colector: String,
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistroArchivo {
    pub dia: String,
    pub titulo: String,
    pub url: String,
    pub fuente: String,
    pub tipo_fuente: String,
    pub colector: String,
    pub area: String,
    pub fecha_pub: String,
    pub score: u32,
    pub temas: Vec<String>,
    pub departamento: String,
    pub snippet: String,
    pub alerta: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumenRecoleccion {
    pub fecha_lima: String,
    pub modo: String,
    pub colectores_activos: Vec<String>,
    pub total_crudos: usize,
    pub total_guardados: usize,
    pub por_colector: Vec<(String, usize)>,
    pub errores: Vec<String>,
}

/// Fecha actual en zona horaria América/Lima (UTC-5, sin DST).
pub fn hoy_lima() -> NaiveDate {
    let lima = FixedOffset::west_opt(5 * 3600).expect("UTC-5 válido");
    Utc::now().with_timezone(&lima).date_naive()
}

/// Limpia etiquetas HTML y entidades frecuentes de descripciones RSS.
pub fn clean_html(raw: &str) -> String {
    let mut sin_tags = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                sin_tags.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => sin_tags.push(ch),
            _ => {}
        }
    }
    let decoded = sin_tags
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");

    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normaliza fechas RFC 2822, RFC 3339, YYYY-MM-DD, YYYYMMDD o español ("15 de marzo de 2026") a YYYY-MM-DD.
pub fn normalizar_fecha(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lima = FixedOffset::west_opt(5 * 3600).expect("UTC-5");
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.with_timezone(&lima).date_naive().to_string());
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&lima).date_naive().to_string());
    }
    if s.len() >= 10 {
        if let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d") {
            return Some(d.to_string());
        }
    }
    if s.len() >= 8 && s[..8].chars().all(|c| c.is_ascii_digit()) {
        if let Ok(d) = NaiveDate::parse_from_str(&s[..8], "%Y%m%d") {
            return Some(d.to_string());
        }
    }
    // Formato español: "15 de marzo de 2026"
    let n = norm_es(s);
    let tokens: Vec<&str> = n.split_whitespace().collect();
    for w in tokens.windows(5) {
        if w[1] == "de" && w[3] == "de" {
            if let (Ok(day), Some(month), Ok(year)) = (
                w[0].parse::<u32>(),
                mes_es(w[2]),
                w[4].trim_matches(|c: char| !c.is_ascii_digit()).parse::<i32>(),
            ) {
                if let Some(d) = NaiveDate::from_ymd_opt(year, month, day) {
                    return Some(d.to_string());
                }
            }
        }
    }
    None
}

fn mes_es(m: &str) -> Option<u32> {
    match m {
        "enero" => Some(1),
        "febrero" => Some(2),
        "marzo" => Some(3),
        "abril" => Some(4),
        "mayo" => Some(5),
        "junio" => Some(6),
        "julio" => Some(7),
        "agosto" => Some(8),
        "setiembre" | "septiembre" => Some(9),
        "octubre" => Some(10),
        "noviembre" => Some(11),
        "diciembre" => Some(12),
        _ => None,
    }
}

/// Parsea un feed XML RSS 2.0 o Atom y desenvuelve URLs de seguimiento (Bing News, UTM).
pub fn parsear_rss_atom(
    xml: &str,
    fuente_default: &str,
    colector: &str,
    query: &str,
) -> Result<Vec<ItemCrudo>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut items = Vec::new();
    let mut in_item = false;
    let mut in_author = false;
    let mut current_tag = String::new();

    let mut titulo = String::new();
    let mut url = String::new();
    let mut fecha = String::new();
    let mut desc = String::new();
    let mut fuente = String::new();

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "item" || name == "entry" {
                    in_item = true;
                    in_author = false;
                    titulo.clear();
                    url.clear();
                    fecha.clear();
                    desc.clear();
                    fuente.clear();
                } else if in_item {
                    if name == "author" {
                        in_author = true;
                    } else if name == "link" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"href" {
                                if let Ok(v) = attr.unescape_value() {
                                    if url.is_empty() {
                                        url = v.into_owned();
                                    }
                                }
                            }
                        }
                    }
                    current_tag = name;
                }
            }
            Ok(Event::Empty(e)) => {
                if in_item {
                    let name = local_name(e.name().as_ref());
                    if name == "link" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"href" {
                                if let Ok(v) = attr.unescape_value() {
                                    if url.is_empty() {
                                        url = v.into_owned();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if in_item && !current_tag.is_empty() {
                    if let Ok(txt) = e.unescape() {
                        assign_field(
                            &current_tag,
                            in_author,
                            txt.as_ref(),
                            &mut titulo,
                            &mut url,
                            &mut fecha,
                            &mut desc,
                            &mut fuente,
                        );
                    }
                }
            }
            Ok(Event::CData(e)) => {
                if in_item && !current_tag.is_empty() {
                    let txt = String::from_utf8_lossy(e.as_ref());
                    assign_field(
                        &current_tag,
                        in_author,
                        txt.as_ref(),
                        &mut titulo,
                        &mut url,
                        &mut fecha,
                        &mut desc,
                        &mut fuente,
                    );
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "author" {
                    in_author = false;
                }
                if name == "item" || name == "entry" {
                    if !titulo.trim().is_empty() || !url.trim().is_empty() {
                        let fecha_norm =
                            normalizar_fecha(&fecha).unwrap_or_else(|| fecha.trim().to_string());
                        let fuente_final = if fuente.trim().is_empty() {
                            fuente_default.to_string()
                        } else {
                            fuente.trim().to_string()
                        };
                        items.push(ItemCrudo {
                            titulo: clean_html(&titulo),
                            url: canonicalizar_url(&url),
                            fecha_pub: fecha_norm,
                            snippet: clean_html(&desc).chars().take(400).collect(),
                            fuente: fuente_final,
                            colector: colector.to_string(),
                            query: query.to_string(),
                        });
                    }
                    in_item = false;
                    current_tag.clear();
                } else if in_item && current_tag == name {
                    current_tag.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("Error parseando XML: {e}")),
            _ => {}
        }
        buf.clear();
    }

    Ok(items)
}

#[allow(clippy::too_many_arguments)]
fn assign_field(
    tag: &str,
    in_author: bool,
    val: &str,
    titulo: &mut String,
    url: &mut String,
    fecha: &mut String,
    desc: &mut String,
    fuente: &mut String,
) {
    match tag {
        "title" => titulo.push_str(val),
        "link" => {
            if url.is_empty() {
                url.push_str(val);
            }
        }
        "pubDate" | "published" | "updated" | "date" => {
            if fecha.is_empty() {
                fecha.push_str(val);
            }
        }
        "description" | "summary" | "content" => {
            if desc.is_empty() {
                desc.push_str(val);
            }
        }
        "source" => fuente.push_str(val),
        "name" if in_author => {
            if fuente.is_empty() {
                fuente.push_str(val);
            }
        }
        _ => {}
    }
}

fn local_name(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    match s.rsplit_once(':') {
        Some((_, tail)) => tail.to_string(),
        None => s.into_owned(),
    }
}

/// Construye la URL de búsqueda RSS de Google News Perú (`hl=es-419&gl=PE&ceid=PE:es-419`).
pub fn gnews_rss_url(query: &str, when: Option<&str>) -> String {
    let q = match when {
        Some(w) if !query.to_ascii_lowercase().contains("when:") => format!("{query} when:{w}"),
        _ => query.to_string(),
    };
    let encoded: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect();
    format!("https://news.google.com/rss/search?q={encoded}&hl=es-419&gl=PE&ceid=PE:es-419")
}

/// Crea el cliente HTTP asíncrono sin proxy corporativo y con TLS puro (`rustls`).
pub fn crear_cliente_http() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .user_agent(UA)
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Error creando cliente reqwest: {e}"))
}

async fn fetch_rss_feeds(client: &Client, cfg: &MonitoreoConfig) -> (Vec<ItemCrudo>, Vec<String>) {
    let mut handles = Vec::new();
    for feed in cfg.feeds.clone() {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let resp = c
                .get(&feed.url)
                .header("Accept-Language", "es-PE,es;q=0.9")
                .send()
                .await
                .map_err(|e| format!("rss:{}: {e}", feed.nombre))?;
            if !resp.status().is_success() {
                return Err(format!("rss:{}: HTTP {}", feed.nombre, resp.status()));
            }
            let body = resp
                .text()
                .await
                .map_err(|e| format!("rss:{}: lectura: {e}", feed.nombre))?;
            if !body.contains('<') {
                return Err(format!("rss:{}: respuesta no XML", feed.nombre));
            }
            parsear_rss_atom(&body, &feed.nombre, "rss", &feed.url)
                .map_err(|e| format!("rss:{}: {e}", feed.nombre))
        }));
    }

    let mut out = Vec::new();
    let mut errs = Vec::new();
    for h in handles {
        match h.await {
            Ok(Ok(items)) => out.extend(items),
            Ok(Err(e)) => errs.push(e),
            Err(e) => errs.push(format!("rss:join: {e}")),
        }
    }
    (out, errs)
}

async fn fetch_gnews_queries(
    client: &Client,
    queries: &[String],
    colector: &str,
    when: Option<&str>,
) -> (Vec<ItemCrudo>, Vec<String>) {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    for (idx, q) in queries.iter().enumerate() {
        if idx > 0 {
            tokio::time::sleep(Duration::from_millis(650)).await;
        }
        let url = gnews_rss_url(q, when);
        let mut intento = 0u8;
        loop {
            match client
                .get(&url)
                .header("Accept-Language", "es-PE,es;q=0.9")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    match resp.text().await {
                        Ok(body) => match parsear_rss_atom(&body, "Google News", colector, q) {
                            Ok(items) => out.extend(items),
                            Err(e) => errs.push(format!("{colector}:{q}: {e}")),
                        },
                        Err(e) => errs.push(format!("{colector}:{q}: {e}")),
                    }
                    break;
                }
                Ok(resp) if resp.status().as_u16() == 429 && intento == 0 => {
                    intento += 1;
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                }
                Ok(resp) => {
                    errs.push(format!("{colector}:{q}: HTTP {}", resp.status()));
                    break;
                }
                Err(e) => {
                    errs.push(format!("{colector}:{q}: {e}"));
                    break;
                }
            }
        }
    }
    (out, errs)
}

async fn fetch_gobpe(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let url = gnews_rss_url("site:gob.pe/institucion/inei ENAPRES", Some("1y"));
    let mut out = Vec::new();
    let mut errs = Vec::new();
    match client
        .get(&url)
        .header("Accept-Language", "es-PE,es;q=0.9")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(body) => match parsear_rss_atom(&body, "gob.pe/INEI", "gobpe", "gobpe:inei") {
                Ok(items) => out.extend(items),
                Err(e) => errs.push(format!("gobpe: {e}")),
            },
            Err(e) => errs.push(format!("gobpe: {e}")),
        },
        Ok(resp) => errs.push(format!("gobpe: HTTP {}", resp.status())),
        Err(e) => errs.push(format!("gobpe: {e}")),
    }
    (out, errs)
}

async fn fetch_openalex(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let url = "https://api.openalex.org/works?search=ENAPRES+OR+%22Encuesta+Nacional+de+Programas+Presupuestales%22&sort=publication_date:desc&per-page=25";
    let mut out = Vec::new();
    let mut errs = Vec::new();
    match client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => {
                if let Some(arr) = v["results"].as_array() {
                    for w in arr {
                        let titulo = w["display_name"].as_str().unwrap_or("").trim().to_string();
                        let link = w["doi"]
                            .as_str()
                            .or_else(|| w["id"].as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let fecha = w["publication_date"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let fuente_repo = w["primary_location"]["source"]["display_name"]
                            .as_str()
                            .unwrap_or("OpenAlex");
                        if !titulo.is_empty() {
                            out.push(ItemCrudo {
                                titulo,
                                url: canonicalizar_url(&link),
                                fecha_pub: fecha,
                                snippet: String::new(),
                                fuente: format!("OpenAlex/{fuente_repo}"),
                                colector: "openalex".to_string(),
                                query: "openalex:enapres".to_string(),
                            });
                        }
                    }
                }
            }
            Err(e) => errs.push(format!("openalex: JSON: {e}")),
        },
        Ok(resp) => errs.push(format!("openalex: HTTP {}", resp.status())),
        Err(e) => errs.push(format!("openalex: {e}")),
    }
    (out, errs)
}

/// Bing News RSS para menciones a la ENAPRES.
pub async fn fetch_bing(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let queries = [
        "ENAPRES INEI",
        "\"Encuesta Nacional de Programas Presupuestales\"",
    ];
    let mut out = Vec::new();
    let mut errores = Vec::new();
    for q in queries {
        let encoded: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect();
        let url = format!("https://www.bing.com/news/search?q={encoded}&format=rss");
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(xml) => match parsear_rss_atom(&xml, "Bing News", "bing", q) {
                    Ok(items) => out.extend(items),
                    Err(e) => errores.push(format!("bing parse ({q}): {e}")),
                },
                Err(e) => errores.push(format!("bing body ({q}): {e}")),
            },
            Ok(resp) => errores.push(format!("bing HTTP {} ({q})", resp.status())),
            Err(e) => errores.push(format!("bing ({q}): {e}")),
        }
    }
    (out, errores)
}

/// YouTube: feeds Atom públicos de canales peruanos (INEI y noticieros, sin API key).
pub async fn fetch_youtube(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let canales = [
        ("UCsmxlN29uHG6agteCa-jFig", "INEI"),
        ("UC5j8-2FT0ZMMBkmK72R4aeA", "RPP Noticias"),
        ("UCkZCoc42IipR1ucqJmIehsA", "TVPerú Noticias"),
        ("UCpSJ5fGhmAME9Kx2D3ZvN3Q", "Latina Noticias"),
        ("UCE3Y1udzjkdo40Fa9Q_5K6A", "Exitosa"),
    ];
    let mut out = Vec::new();
    let mut errores = Vec::new();
    for (cid, nombre) in canales {
        let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={cid}");
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(xml) => match parsear_rss_atom(&xml, &format!("YouTube/{nombre}"), "youtube", cid) {
                    Ok(items) => out.extend(items),
                    Err(e) => errores.push(format!("youtube parse ({nombre}): {e}")),
                },
                Err(e) => errores.push(format!("youtube body ({nombre}): {e}")),
            },
            Ok(resp) => errores.push(format!("youtube HTTP {} ({nombre})", resp.status())),
            Err(e) => errores.push(format!("youtube ({nombre}): {e}")),
        }
    }
    (out, errores)
}

/// Repositorios académicos abiertos: LA Referencia (ALICIA Perú) y OpenAIRE.
pub async fn fetch_repositorios(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let mut out = Vec::new();
    let mut errores = Vec::new();

    let url_laref = "https://www.lareferencia.info/vufind/api/v1/search?lookfor=ENAPRES&type=AllFields&limit=25";
    match client.get(url_laref).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => {
                if let Some(recs) = v.get("records").and_then(|x| x.as_array()) {
                    for r in recs {
                        let titulo = r["title"].as_str().unwrap_or("").trim().to_string();
                        if titulo.is_empty() {
                            continue;
                        }
                        let link = r["urls"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|u| u["url"].as_str())
                            .unwrap_or("")
                            .to_string();
                        if link.is_empty() {
                            continue;
                        }
                        let fecha = r["publicationDates"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|d| d.as_str())
                            .and_then(|s| {
                                normalizar_fecha(s).or_else(|| {
                                    let y = s.trim();
                                    if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) {
                                        Some(format!("{y}-01-01"))
                                    } else {
                                        None
                                    }
                                })
                            })
                            .unwrap_or_else(|| hoy_lima().to_string());
                        out.push(ItemCrudo {
                            titulo,
                            url: canonicalizar_url(&link),
                            fecha_pub: fecha,
                            snippet: r["summary"]
                                .as_array()
                                .and_then(|a| a.first())
                                .and_then(|s| s.as_str())
                                .unwrap_or("")
                                .chars()
                                .take(240)
                                .collect(),
                            fuente: "LA Referencia / ALICIA".to_string(),
                            colector: "repositorios".to_string(),
                            query: "lareferencia:ENAPRES".to_string(),
                        });
                    }
                }
            }
            Err(e) => errores.push(format!("lareferencia json: {e}")),
        },
        Ok(resp) => errores.push(format!("lareferencia HTTP {}", resp.status())),
        Err(e) => errores.push(format!("lareferencia: {e}")),
    }

    let url_oa = "https://api.openaire.eu/search/publications?keywords=ENAPRES&format=json&size=20";
    match client.get(url_oa).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => {
                if let Some(arr) = v["response"]["results"]["result"].as_array() {
                    for r in arr {
                        let entity = &r["metadata"]["oaf:entity"]["oaf:result"];
                        let titulo = extract_openaire_str(&entity["title"]);
                        if titulo.is_empty() {
                            continue;
                        }
                        let fecha = extract_openaire_str(&entity["dateofacceptance"]);
                        let fecha_norm = normalizar_fecha(&fecha)
                            .unwrap_or_else(|| hoy_lima().to_string());
                        let url_rec = extract_openaire_url(entity);
                        if url_rec.is_empty() {
                            continue;
                        }
                        out.push(ItemCrudo {
                            titulo,
                            url: canonicalizar_url(&url_rec),
                            fecha_pub: fecha_norm,
                            snippet: extract_openaire_str(&entity["description"])
                                .chars()
                                .take(240)
                                .collect(),
                            fuente: "OpenAIRE".to_string(),
                            colector: "repositorios".to_string(),
                            query: "openaire:ENAPRES".to_string(),
                        });
                    }
                }
            }
            Err(e) => errores.push(format!("openaire json: {e}")),
        },
        Ok(resp) => errores.push(format!("openaire HTTP {}", resp.status())),
        Err(e) => errores.push(format!("openaire: {e}")),
    }

    (out, errores)
}

fn extract_openaire_str(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return clean_html(s);
    }
    if let Some(s) = v.get("$").and_then(|x| x.as_str()) {
        return clean_html(s);
    }
    if let Some(arr) = v.as_array() {
        for item in arr {
            let s = extract_openaire_str(item);
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

fn extract_openaire_url(entity: &Value) -> String {
    let inst = &entity["children"]["instance"];
    let try_inst = |obj: &Value| -> String {
        let wr = &obj["webresource"];
        if let Some(u) = wr["url"]["$"].as_str() {
            return u.to_string();
        }
        if let Some(arr) = wr.as_array() {
            for w in arr {
                if let Some(u) = w["url"]["$"].as_str() {
                    return u.to_string();
                }
            }
        }
        String::new()
    };
    if let Some(arr) = inst.as_array() {
        for obj in arr {
            let u = try_inst(obj);
            if !u.is_empty() {
                return u;
            }
        }
    } else {
        return try_inst(inst);
    }
    String::new()
}

/// GDELT 2.0 Doc API para menciones a ENAPRES.
pub async fn fetch_gdelt(client: &Client) -> (Vec<ItemCrudo>, Vec<String>) {
    let url = "https://api.gdeltproject.org/api/v2/doc/doc?query=ENAPRES%20INEI&mode=ArtList&maxrecords=25&format=json";
    let mut out = Vec::new();
    let mut errores = Vec::new();
    match client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => {
                if let Some(arts) = v["articles"].as_array() {
                    for a in arts {
                        let titulo = a["title"].as_str().unwrap_or("").trim().to_string();
                        let link = a["url"].as_str().unwrap_or("").trim().to_string();
                        if titulo.is_empty() || link.is_empty() {
                            continue;
                        }
                        let seendate = a["seendate"].as_str().unwrap_or("");
                        let fecha = normalizar_fecha(seendate)
                            .unwrap_or_else(|| hoy_lima().to_string());
                        out.push(ItemCrudo {
                            titulo,
                            url: canonicalizar_url(&link),
                            fecha_pub: fecha,
                            snippet: String::new(),
                            fuente: a["domain"].as_str().unwrap_or("GDELT").to_string(),
                            colector: "gdelt".to_string(),
                            query: "gdelt:ENAPRES".to_string(),
                        });
                    }
                }
            }
            Err(e) => errores.push(format!("gdelt json: {e}")),
        },
        Ok(resp) => errores.push(format!("gdelt HTTP {}", resp.status())),
        Err(e) => errores.push(format!("gdelt: {e}")),
    }
    (out, errores)
}

/// Vigila colecciones oficiales del INEI en gob.pe para detectar boletines/libros no catalogados.
/// Compara por URL, ID numérico de gob.pe y título normalizado para evitar falsos positivos con enlaces de `m.inei.gob.pe`.
pub async fn vigilar_catalogo_gobpe(
    client: &Client,
    catalogo_urls: &HashSet<String>,
    catalogo_titulos_norm: &HashSet<String>,
) -> (Vec<Value>, Vec<String>) {
    let colecciones = [
        ("6094", "Seguridad ciudadana", "boletin"),
        ("98311", "Servicios básicos", "boletin"),
        ("21831", "Seguridad ciudadana", "publicacion"),
        ("21867", "General", "publicacion"),
    ];
    let mut pendientes = Vec::new();
    let mut errores = Vec::new();
    let mut vistos = HashSet::new();

    // Extraer IDs numéricos de gob.pe ya presentes en el catálogo
    let ids_conocidos: HashSet<String> = catalogo_urls
        .iter()
        .filter_map(|u| {
            u.split("/informes-publicaciones/")
                .nth(1)
                .and_then(|s| s.split('-').next())
                .filter(|id| id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty())
                .map(str::to_string)
        })
        .collect();

    for (cid, tema, tipo) in colecciones {
        let url = format!("https://www.gob.pe/institucion/inei/colecciones/{cid}");
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(html) => {
                    let mut rest = html.as_str();
                    while let Some(pos) = rest.find("/institucion/inei/informes-publicaciones/") {
                        let sub = &rest[pos..];
                        let end_q = sub.find('"').unwrap_or(sub.len());
                        let rel = &sub[..end_q];
                        let full = format!("https://www.gob.pe{rel}");
                        let gob_id = rel
                            .split("/informes-publicaciones/")
                            .nth(1)
                            .and_then(|s| s.split('-').next())
                            .unwrap_or("");
                        if let Some(gt) = sub[end_q..].find('>') {
                            let after = &sub[end_q + gt + 1..];
                            let end_a = after.find("</a>").unwrap_or(0);
                            let titulo = clean_html(&after[..end_a]);
                            let t_low = norm_es(&titulo);
                            let es_enapres = (t_low.contains("semestre movil") && t_low.contains("seguridad ciudadana"))
                                || (t_low.contains("ano movil") && t_low.contains("servicios basicos"))
                                || t_low.starts_with("victimizacion en el peru")
                                || t_low.starts_with("acceso a los servicios basicos en el peru")
                                || t_low.contains("encuesta nacional de programas presupuestales");
                            // Solo años recientes (2025/2026+) y no catalogados por URL, ID ni título
                            let es_reciente = t_low.contains("2025") || t_low.contains("2026") || t_low.contains("2027");
                            let ya_esta = catalogo_urls.contains(&full)
                                || (!gob_id.is_empty() && ids_conocidos.contains(gob_id))
                                || catalogo_titulos_norm.contains(&t_low);
                            if es_enapres
                                && es_reciente
                                && !titulo.is_empty()
                                && !ya_esta
                                && vistos.insert(full.clone())
                            {
                                pendientes.push(serde_json::json!({
                                    "titulo": titulo,
                                    "url": full,
                                    "tema": tema,
                                    "tipo": tipo,
                                    "coleccion": cid,
                                    "detectado": hoy_lima().to_string(),
                                }));
                            }
                        }
                        rest = &sub[end_q.max(1)..];
                    }
                }
                Err(e) => errores.push(format!("vigilar gob.pe {cid} body: {e}")),
            },
            Ok(resp) => errores.push(format!("vigilar gob.pe {cid} HTTP {}", resp.status())),
            Err(e) => errores.push(format!("vigilar gob.pe {cid}: {e}")),
        }
    }
    (pendientes, errores)
}

/// Filtra, clasifica y deduplica ítems recolectados para convertirlos en `RegistroArchivo`.
pub fn procesar_crudos(
    items: &[ItemCrudo],
    cfg: &MonitoreoConfig,
    fecha_fallback: &str,
) -> Vec<RegistroArchivo> {
    let mut vistos = HashSet::new();
    let mut out = Vec::new();

    for it in items {
        let url_canon = canonicalizar_url(&it.url);
        let clave = clave_dedup(&it.titulo, &it.fuente, &url_canon);
        if !vistos.insert(clave) {
            continue;
        }

        let clas = if it.colector == "inseguridad" {
            clasificar_area(
                "inseguridad",
                &it.titulo,
                &it.snippet,
                &url_canon,
                Some(&cfg.taxonomia_inseguridad),
            )
            .map(|(s, t)| ("inseguridad".to_string(), s, t, String::new()))
        } else if it.colector == "servicios" {
            clasificar_area(
                "servicios",
                &it.titulo,
                &it.snippet,
                &url_canon,
                Some(&cfg.taxonomia_servicios),
            )
            .map(|(s, t)| ("servicios".to_string(), s, t, String::new()))
        } else if it.colector == "oficial" {
            Some((
                "enapres".to_string(),
                10,
                vec!["oficial".to_string()],
                String::new(),
            ))
        } else {
            score_enapres(&it.titulo, &it.snippet, &cfg.taxonomia)
                .map(|(s, t, al)| ("enapres".to_string(), s, t, al))
        };

        if let Some((area, score, temas, alerta)) = clas {
            let dia = if it.fecha_pub.len() >= 10 {
                it.fecha_pub[..10].to_string()
            } else {
                fecha_fallback.to_string()
            };
            let depto = inferir_departamento_texto(&it.titulo, &it.snippet, &it.fuente);
            out.push(RegistroArchivo {
                dia,
                titulo: it.titulo.clone(),
                url: url_canon.clone(),
                fuente: it.fuente.clone(),
                tipo_fuente: tipo_fuente(&it.fuente, &url_canon).to_string(),
                colector: it.colector.clone(),
                area,
                fecha_pub: it.fecha_pub.clone(),
                score,
                temas,
                departamento: depto,
                snippet: it.snippet.clone(),
                alerta,
            });
        }
    }

    out
}

/// Ejecuta la recolección (o `--offline-check` sin red).
pub async fn ejecutar_recoleccion(
    cfg: &MonitoreoConfig,
    solo: Option<&[String]>,
    offline_check: bool,
) -> Result<(Vec<RegistroArchivo>, ResumenRecoleccion), String> {
    let todos = vec![
        "oficial".to_string(),
        "rss".to_string(),
        "gnews".to_string(),
        "bing".to_string(),
        "youtube".to_string(),
        "gobpe".to_string(),
        "openalex".to_string(),
        "repositorios".to_string(),
        "gdelt".to_string(),
        "inseguridad".to_string(),
        "servicios".to_string(),
    ];
    let activos: Vec<String> = match solo {
        Some(list) if !list.is_empty() => list.iter().map(|s| s.to_ascii_lowercase()).collect(),
        _ => todos,
    };

    let fecha_hoy = hoy_lima().to_string();

    if offline_check {
        let mut por_col = Vec::new();
        let mut registros = Vec::new();
        for c in &activos {
            let n = match c.as_str() {
                "oficial" => {
                    for o in &cfg.oficial {
                        let url_c = canonicalizar_url(&o.url);
                        let dia = if o.fecha_pub.len() >= 10 {
                            o.fecha_pub[..10].to_string()
                        } else {
                            fecha_hoy.clone()
                        };
                        registros.push(RegistroArchivo {
                            dia,
                            titulo: o.titulo.clone(),
                            url: url_c.clone(),
                            fuente: o.fuente.clone(),
                            tipo_fuente: tipo_fuente(&o.fuente, &url_c).to_string(),
                            colector: "oficial".to_string(),
                            area: "enapres".to_string(),
                            fecha_pub: o.fecha_pub.clone(),
                            score: o.score,
                            temas: o.temas.clone(),
                            departamento: inferir_departamento_texto(
                                &o.titulo,
                                &o.snippet,
                                &o.fuente,
                            ),
                            snippet: o.snippet.clone(),
                            alerta: o.alerta_ruido.clone(),
                        });
                    }
                    cfg.oficial.len()
                }
                "rss" => cfg.feeds.len(),
                "gnews" => cfg.queries_enapres.len(),
                "inseguridad" => cfg.queries_inseguridad.len(),
                "servicios" => cfg.queries_servicios.len(),
                "gobpe" | "openalex" | "bing" | "youtube" | "repositorios" | "gdelt" => 1,
                _ => 0,
            };
            por_col.push((c.clone(), n));
        }

        let resumen = ResumenRecoleccion {
            fecha_lima: fecha_hoy,
            modo: "offline-check".to_string(),
            colectores_activos: activos,
            total_crudos: registros.len(),
            total_guardados: registros.len(),
            por_colector: por_col,
            errores: Vec::new(),
        };
        return Ok((registros, resumen));
    }

    let client = crear_cliente_http()?;
    let mut crudos = Vec::new();
    let mut por_col = Vec::new();
    let mut errores = Vec::new();

    for col in &activos {
        match col.as_str() {
            "oficial" => {
                let mut n = 0usize;
                for o in &cfg.oficial {
                    crudos.push(ItemCrudo {
                        titulo: o.titulo.clone(),
                        url: canonicalizar_url(&o.url),
                        fecha_pub: o.fecha_pub.clone(),
                        snippet: o.snippet.clone(),
                        fuente: o.fuente.clone(),
                        colector: "oficial".to_string(),
                        query: o.query.clone(),
                    });
                    n += 1;
                }
                por_col.push(("oficial".to_string(), n));
            }
            "rss" => {
                let (items, errs) = fetch_rss_feeds(&client, cfg).await;
                por_col.push(("rss".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "gnews" => {
                let (items, errs) =
                    fetch_gnews_queries(&client, &cfg.queries_enapres, "gnews", Some("7d")).await;
                por_col.push(("gnews".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "inseguridad" => {
                let (items, errs) = fetch_gnews_queries(
                    &client,
                    &cfg.queries_inseguridad,
                    "inseguridad",
                    Some("3d"),
                )
                .await;
                por_col.push(("inseguridad".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "servicios" => {
                let (items, errs) =
                    fetch_gnews_queries(&client, &cfg.queries_servicios, "servicios", Some("3d"))
                        .await;
                por_col.push(("servicios".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "gobpe" => {
                let (items, errs) = fetch_gobpe(&client).await;
                por_col.push(("gobpe".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "openalex" => {
                let (items, errs) = fetch_openalex(&client).await;
                por_col.push(("openalex".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "bing" => {
                let (items, errs) = fetch_bing(&client).await;
                por_col.push(("bing".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "youtube" => {
                let (items, errs) = fetch_youtube(&client).await;
                por_col.push(("youtube".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "repositorios" => {
                let (items, errs) = fetch_repositorios(&client).await;
                por_col.push(("repositorios".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            "gdelt" => {
                let (items, errs) = fetch_gdelt(&client).await;
                por_col.push(("gdelt".to_string(), items.len()));
                crudos.extend(items);
                errores.extend(errs);
            }
            otro => {
                errores.push(format!("Colector desconocido omitido: {otro}"));
            }
        }
    }

    let total_crudos = crudos.len();
    let guardados = procesar_crudos(&crudos, cfg, &fecha_hoy);
    let resumen = ResumenRecoleccion {
        fecha_lima: fecha_hoy,
        modo: "online".to_string(),
        colectores_activos: activos,
        total_crudos,
        total_guardados: guardados.len(),
        por_colector: por_col,
        errores,
    };
    Ok((guardados, resumen))
}
