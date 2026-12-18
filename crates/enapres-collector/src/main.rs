//! CLI de `enapres-collector`:
//! - `recolectar --config <dir> --salida <dir> [--solo rss,gobpe,openalex,...] [--offline-check]`
//! - `clasificar --entrada <json> --config <dir> --salida <json> [--area auto|inseguridad|servicios|enapres]`
//! - `archivar-mes --entrada <dir> --mes YYYY-MM --salida <archivo.jsonl.gz>`

use chrono::{FixedOffset, Utc};
use enapres_collector::archivo::archivar_mes;
use enapres_collector::clasificador::{canonicalizar_url, clasificar_lote, NotaEntrada};
use enapres_collector::colectores::{
    crear_cliente_http, ejecutar_recoleccion, vigilar_catalogo_gobpe, RegistroArchivo,
};
use enapres_collector::config::MonitoreoConfig;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[enapres-collector] ERROR: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        print_usage();
        return Err("Falta subcomando (recolectar | clasificar | archivar-mes)".to_string());
    }

    match args[1].as_str() {
        "recolectar" => cmd_recolectar(&args[2..]).await,
        "clasificar" => cmd_clasificar(&args[2..]),
        "archivar-mes" => cmd_archivar_mes(&args[2..]),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        otro => {
            print_usage();
            Err(format!("Subcomando desconocido: {otro}"))
        }
    }
}

fn print_usage() {
    eprintln!(
        "Uso: enapres-collector <subcomando> [opciones]\n\
         \nSubcomandos:\n\
         \t recolectar   --config <dir> --salida <dir> [--actualizar-bases <dir>] [--solo rss,gobpe,bing,youtube,openalex,repositorios,gdelt,gnews,inseguridad,servicios,oficial] [--offline-check]\n\
         \t clasificar   --entrada <json> --config <dir> --salida <json> [--area auto|inseguridad|servicios|enapres]\n\
         \t archivar-mes --entrada <dir> --mes YYYY-MM --salida <archivo.jsonl.gz>"
    );
}

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

async fn cmd_recolectar(args: &[String]) -> Result<(), String> {
    let cfg_dir = PathBuf::from(
        arg_val(args, "--config").ok_or("Falta argumento obligatorio --config <dir>")?,
    );
    let salida_dir = PathBuf::from(
        arg_val(args, "--salida").ok_or("Falta argumento obligatorio --salida <dir>")?,
    );
    let solo_vec: Option<Vec<String>> = arg_val(args, "--solo").map(|s| {
        s.split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect()
    });
    let offline_check = has_flag(args, "--offline-check");

    let cfg = MonitoreoConfig::cargar(&cfg_dir)?;
    let (registros, resumen) =
        ejecutar_recoleccion(&cfg, solo_vec.as_deref(), offline_check).await?;

    fs::create_dir_all(&salida_dir)
        .map_err(|e| format!("Error creando {}: {e}", salida_dir.display()))?;

    let archivo_dia = salida_dir.join(format!("{}.jsonl.gz", resumen.fecha_lima));
    let f = File::create(&archivo_dia)
        .map_err(|e| format!("Error creando {}: {e}", archivo_dia.display()))?;
    let mut gz = GzEncoder::new(f, Compression::default());
    for reg in &registros {
        let line = serde_json::to_string(reg).map_err(|e| e.to_string())?;
        writeln!(gz, "{line}").map_err(|e| e.to_string())?;
    }
    gz.finish().map_err(|e| e.to_string())?;

    let resumen_path = salida_dir.join("ultimo_resumen.json");
    let resumen_txt = serde_json::to_string_pretty(&resumen).map_err(|e| e.to_string())?;
    fs::write(&resumen_path, &resumen_txt).map_err(|e| e.to_string())?;

    if let Some(bases_radar) = arg_val(args, "--actualizar-bases") {
        let stats = fusionar_en_bases_radar(Path::new(&bases_radar), &registros, offline_check).await?;
        eprintln!("[enapres-collector] Bases Radar Web actualizadas: {stats}");
    }

    println!("{resumen_txt}");
    Ok(())
}

/// Fusiona incrementalmente menciones y noticias nuevas en `bases/radar_web/` (sin duplicar por URL).
async fn fusionar_en_bases_radar(
    bases_dir: &Path,
    registros: &[RegistroArchivo],
    offline_check: bool,
) -> Result<String, String> {
    let lima = FixedOffset::west_opt(5 * 3600).expect("UTC-5");
    let ahora = Utc::now()
        .with_timezone(&lima)
        .format("%Y-%m-%d %H:%M")
        .to_string();

    // 1. Fusionar menciones en `menciones.json`
    let menc_path = bases_dir.join("menciones.json");
    let mut menc_doc: Value = if menc_path.exists() {
        let txt = fs::read_to_string(&menc_path).map_err(|e| e.to_string())?;
        serde_json::from_str(&txt).unwrap_or_else(|_| json!({"actualizado": ahora, "max_live": 31, "items": []}))
    } else {
        json!({"actualizado": ahora, "max_live": 31, "items": []})
    };
    let mut items_menc = menc_doc["items"].as_array().cloned().unwrap_or_default();
    let mut urls_menc: HashSet<String> = items_menc
        .iter()
        .filter_map(|v| v["url"].as_str().map(canonicalizar_url))
        .collect();
    let mut nuevas_menc = 0usize;
    for r in registros.iter().filter(|r| r.area == "enapres") {
        let uc = canonicalizar_url(&r.url);
        if urls_menc.insert(uc.clone()) {
            items_menc.push(json!({
                "titulo": r.titulo,
                "url": uc,
                "fuente": r.fuente,
                "tipo_fuente": r.tipo_fuente,
                "colector": r.colector,
                "fecha_pub": r.fecha_pub,
                "snippet": r.snippet,
                "score": r.score,
                "temas": r.temas,
                "alerta": r.alerta,
            }));
            nuevas_menc += 1;
        }
    }
    menc_doc["actualizado"] = json!(ahora);
    menc_doc["items"] = Value::Array(items_menc);
    fs::write(&menc_path, serde_json::to_string_pretty(&menc_doc).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;

    // 2. Fusionar noticias por área y mes en `noticias/<area>/<YYYY-MM>.json`
    let mut por_area_mes: BTreeMap<(&str, String), Vec<&RegistroArchivo>> = BTreeMap::new();
    for r in registros
        .iter()
        .filter(|r| r.area == "inseguridad" || r.area == "servicios")
    {
        let mes = if r.dia.len() >= 7 {
            r.dia[..7].to_string()
        } else {
            ahora[..7].to_string()
        };
        por_area_mes.entry((r.area.as_str(), mes)).or_default().push(r);
    }
    let mut nuevas_not = 0usize;
    for ((area, mes), lote) in por_area_mes {
        let dir = bases_dir.join("noticias").join(area);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let fpath = dir.join(format!("{mes}.json"));
        let mut doc: Value = if fpath.exists() {
            let txt = fs::read_to_string(&fpath).map_err(|e| e.to_string())?;
            serde_json::from_str(&txt)
                .unwrap_or_else(|_| json!({"mes": mes, "actualizado": ahora, "items": [], "n": 0}))
        } else {
            json!({"mes": mes, "actualizado": ahora, "items": [], "n": 0})
        };
        let mut items = doc["items"].as_array().cloned().unwrap_or_default();
        let mut urls: HashSet<String> = items
            .iter()
            .filter_map(|v| {
                v["url_canon"]
                    .as_str()
                    .or_else(|| v["url"].as_str())
                    .map(canonicalizar_url)
            })
            .collect();
        for r in lote {
            let uc = canonicalizar_url(&r.url);
            if urls.insert(uc.clone()) {
                let ubigeo = if r.departamento.is_empty() {
                    vec![]
                } else {
                    vec![r.departamento.clone()]
                };
                items.push(json!({
                    "url": uc,
                    "url_canon": uc,
                    "titulo": r.titulo,
                    "fuente": r.fuente,
                    "tipo_fuente": r.tipo_fuente,
                    "colector": r.colector,
                    "fecha_pub": r.fecha_pub,
                    "snippet": r.snippet,
                    "temas": r.temas,
                    "descartar": false,
                    "ubigeo": ubigeo,
                    "score": r.score,
                    "area": area,
                    "agregado": ahora,
                }));
                nuevas_not += 1;
            }
        }
        let n = items.len();
        doc["actualizado"] = json!(ahora);
        doc["n"] = json!(n);
        doc["items"] = Value::Array(items);
        fs::write(&fpath, serde_json::to_string(&doc).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    }

    // 3. Vigilar catálogo oficial INEI en gob.pe (solo en modo online)
    let mut n_pend = 0usize;
    if !offline_check {
        let mut cat_urls: HashSet<String> = HashSet::new();
        let mut cat_tits: HashSet<String> = HashSet::new();
        for fname in ["catalogo.json", "data.json"] {
            if let Ok(txt) = fs::read_to_string(bases_dir.join(fname)) {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&txt) {
                    for it in arr {
                        if let Some(u) = it["url"].as_str().or_else(|| it["u"].as_str()) {
                            cat_urls.insert(u.to_string());
                        }
                        if let Some(t) = it["titulo"].as_str().or_else(|| it["t"].as_str()) {
                            cat_tits.insert(enapres_domain::norm_es(t));
                        }
                    }
                }
            }
        }
        if let Ok(client) = crear_cliente_http() {
            let (pend, _errs) = vigilar_catalogo_gobpe(&client, &cat_urls, &cat_tits).await;
            n_pend = pend.len();
            let pend_path = bases_dir.join("catalogo_pendientes.json");
            let _ = fs::write(
                &pend_path,
                serde_json::to_string_pretty(&json!({"actualizado": ahora, "pendientes": pend}))
                    .unwrap_or_default(),
            );
        }
    }

    Ok(format!(
        "+{nuevas_menc} menciones, +{nuevas_not} noticias, {n_pend} pendientes gob.pe (corte {ahora})"
    ))
}

fn cmd_clasificar(args: &[String]) -> Result<(), String> {
    let entrada = PathBuf::from(
        arg_val(args, "--entrada").ok_or("Falta argumento obligatorio --entrada <json>")?,
    );
    let cfg_dir = PathBuf::from(
        arg_val(args, "--config").ok_or("Falta argumento obligatorio --config <dir>")?,
    );
    let salida = PathBuf::from(
        arg_val(args, "--salida").ok_or("Falta argumento obligatorio --salida <json>")?,
    );
    let area = arg_val(args, "--area");

    let cfg = MonitoreoConfig::cargar(&cfg_dir)?;
    let raw = fs::read_to_string(&entrada)
        .map_err(|e| format!("Error leyendo {}: {e}", entrada.display()))?;
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("JSON inválido {}: {e}", entrada.display()))?;

    let arr_val = if val.is_array() {
        val
    } else if val.get("items").is_some() {
        val["items"].clone()
    } else if val.get("noticias").is_some() {
        val["noticias"].clone()
    } else {
        return Err("El JSON de entrada debe ser un array o contener 'items'/'noticias'".to_string());
    };

    let notas_in: Vec<NotaEntrada> =
        serde_json::from_value(arr_val).map_err(|e| format!("Error parseando entradas: {e}"))?;

    let (clasificadas, clusters) = clasificar_lote(
        &notas_in,
        area.as_deref(),
        &cfg.taxonomia,
        &cfg.taxonomia_inseguridad,
        &cfg.taxonomia_servicios,
    );

    if let Some(parent) = salida.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    let payload = json!({
        "total_entrada": notas_in.len(),
        "total_clasificadas": clasificadas.len(),
        "total_clusters": clusters.len(),
        "clasificadas": clasificadas,
        "clusters": clusters,
    });
    let txt = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    fs::write(&salida, &txt).map_err(|e| format!("Error escribiendo {}: {e}", salida.display()))?;

    println!(
        "[enapres-collector] Clasificadas {} de {} notas en {} clusters -> {}",
        clasificadas.len(),
        notas_in.len(),
        clusters.len(),
        salida.display()
    );
    Ok(())
}

fn cmd_archivar_mes(args: &[String]) -> Result<(), String> {
    let entrada = PathBuf::from(
        arg_val(args, "--entrada").ok_or("Falta argumento obligatorio --entrada <dir>")?,
    );
    let mes = arg_val(args, "--mes").ok_or("Falta argumento obligatorio --mes YYYY-MM")?;
    let salida = PathBuf::from(
        arg_val(args, "--salida").ok_or("Falta argumento obligatorio --salida <archivo.jsonl.gz>")?,
    );

    let resumen = archivar_mes(&entrada, &mes, &salida)?;
    let txt = serde_json::to_string_pretty(&resumen).map_err(|e| e.to_string())?;
    println!("{txt}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use enapres_collector::archivo::archivar_mes;
    use enapres_collector::clasificador::{
        agrupar_jaccard, canonicalizar_url, clasificar_area, clasificar_lote,
        inferir_departamento_texto, score_enapres, similitud_jaccard, tipo_fuente, NotaEntrada,
        TIPO_NOTICIAS, TIPO_REDES,
    };
    use enapres_collector::colectores::{ejecutar_recoleccion, normalizar_fecha, parsear_rss_atom};
    use enapres_collector::config::MonitoreoConfig;
    use enapres_domain::{DIAS_ECO, UMBRAL_JACCARD};
    use flate2::read::GzDecoder;
    use std::fs::{self, File};
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;

    fn ruta_monitoreo_cfg() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../bases/radar_web/monitoreo_cfg")
    }

    #[test]
    fn test_carga_taxonomia_real_desde_monitoreo_cfg() {
        let cfg_dir = ruta_monitoreo_cfg();
        let cfg = MonitoreoConfig::cargar(&cfg_dir).expect("Debe cargar monitoreo_cfg real");
        assert!(
            cfg.taxonomia.anclas.iter().any(|a| a == "enapres"),
            "taxonomia.csv debe contener ancla 'enapres'"
        );
        assert!(
            cfg.taxonomia.temas.len() >= 10,
            "taxonomia.csv debe contener temas ENAPRES"
        );
        assert!(!cfg.feeds.is_empty(), "feeds.txt debe tener feeds");
        assert!(
            !cfg.medios.prensa.is_empty() && !cfg.medios.redes.is_empty(),
            "medios.txt debe tener [prensa] y [redes]"
        );
        assert!(
            !cfg.queries_inseguridad.is_empty() && !cfg.queries_servicios.is_empty(),
            "queries de inseguridad y servicios deben existir"
        );
        assert!(
            !cfg.taxonomia_inseguridad.anclas.is_empty(),
            "taxonomia_inseguridad.csv debe cargar anclas"
        );
        assert!(
            !cfg.taxonomia_servicios.anclas.is_empty(),
            "taxonomia_servicios.csv debe cargar anclas"
        );
    }

    #[test]
    fn test_clasificacion_titulares_inseguridad_consumados_vs_tentativas() {
        let r1 = clasificar_area(
            "inseguridad",
            "Detienen a banda de extorsión que exigía cobro de cupo a transportistas en Trujillo",
            "Los delincuentes operaban bajo la modalidad gota a gota.",
            "https://rpp.pe/peru/la-libertad/extorsion-trujillo",
            None,
        )
        .expect("Extorsión consumada debe clasificar");
        assert!(r1.1.contains(&"Extorsión".to_string()));
        assert!(r1.0 >= 3);

        // Tentativa debe excluirse (P424 excluye intentos)
        let r_intento = clasificar_area(
            "inseguridad",
            "Frustran intento de secuestro de empresario en San Isidro",
            "La policía evitó el hecho.",
            "https://elcomercio.pe/lima/frustran-hecho",
            None,
        );
        assert!(
            r_intento.is_none(),
            "Intento de secuestro NO debe entrar al corpus de hechos consumados"
        );

        // Percepción sin delito concreto debe excluirse
        let r_perc = clasificar_area(
            "inseguridad",
            "Crece percepción de inseguridad al caminar solo de noche en el país",
            "Según encuesta de victimización ciudadana.",
            "https://gestion.pe/peru/percepcion",
            None,
        );
        assert!(r_perc.is_none(), "Solo percepción debe excluirse");

        // Exclusión de ruido (fútbol)
        let r_ruido = clasificar_area(
            "inseguridad",
            "Polémica en la Liga 1 por robo de balón en partido de fútbol",
            "",
            "https://depor.com/futbol",
            None,
        );
        assert!(r_ruido.is_none());
    }

    #[test]
    fn test_clasificacion_titulares_servicios_e_indicadores() {
        let s1 = clasificar_area(
            "servicios",
            "Sedapal anuncia corte de agua potable en Comas y San Juan de Lurigancho",
            "Vecinos denuncian también colapso de desagüe y aniego en avenidas principales.",
            "https://andina.pe/agencia/noticia-sedapal-corte.aspx",
            None,
        )
        .expect("Corte de agua + desagüe debe clasificar");
        assert!(s1.1.contains(&"Agua por red pública".to_string()));
        assert!(s1.1.contains(&"Alcantarillado".to_string()));

        let s2 = clasificar_area(
            "servicios",
            "Índice de Progreso Social muestra brecha en electricidad y saneamiento rural",
            "El indicador de acceso a electricidad cayó en regiones amazónicas.",
            "https://gestion.pe/economia/indicador-progreso-social",
            None,
        )
        .expect("Indicador + servicios debe clasificar");
        assert!(s2.1.contains(&"Indicadores de servicios".to_string()));
        assert!(s2.1.contains(&"Energía eléctrica".to_string()));

        // Exclusiones de servicios
        let s_coco = clasificar_area(
            "servicios",
            "Beneficios del agua de coco para la hidratación deportiva",
            "",
            "https://salud.pe/agua-de-coco",
            None,
        );
        assert!(s_coco.is_none());

        let s_enapres = clasificar_area(
            "servicios",
            "INEI publica resultados ENAPRES sobre agua potable",
            "",
            "https://gob.pe/inei/enapres",
            None,
        );
        assert!(
            s_enapres.is_none(),
            "Menciones ENAPRES van a su propio corpus, no a noticias de servicios"
        );
    }

    #[test]
    fn test_score_enapres_real_y_filtro_farmaco() {
        let cfg = MonitoreoConfig::cargar(&ruta_monitoreo_cfg()).unwrap();
        let ok = score_enapres(
            "INEI: ENAPRES reporta mejora en acceso a agua potable y energía eléctrica",
            "Según la Encuesta Nacional de Programas Presupuestales del INEI.",
            &cfg.taxonomia,
        )
        .expect("Mención ENAPRES válida");
        assert!(ok.0 >= 3);
        assert!(!ok.1.is_empty());

        let farm = score_enapres(
            "Enapres 10 mg comprimido recubierto precio en farmacias",
            "Principio activo enalapril maleato para hipertensión.",
            &cfg.taxonomia,
        );
        assert!(farm.is_none(), "Fármaco homónimo debe filtrarse");
    }

    #[test]
    fn test_canonicalizacion_url_y_desenvuelto_bing_news() {
        let bing = "https://www.bing.com/news/apiclick.aspx?ref=FexRss&aid=&tid=abc123&url=https%3A%2F%2Frpp.pe%2Fperu%2Factualidad%2Fnoticia-123%3Futm_source%3Dbing%26utm_medium%3Drss%26id%3D42&c=999";
        let canon = canonicalizar_url(bing);
        assert_eq!(canon, "https://rpp.pe/peru/actualidad/noticia-123?id=42");

        let direct = "HTTPS://ElComercio.pe/lima/nota/?fbclid=xyz&utm_campaign=test#seccion";
        assert_eq!(canonicalizar_url(direct), "https://elcomercio.pe/lima/nota");

        assert_eq!(
            tipo_fuente("Facebook INEI", "https://www.facebook.com/share/p/123"),
            TIPO_REDES
        );
        assert_eq!(
            tipo_fuente("RPP", "https://rpp.pe/peru/nota"),
            TIPO_NOTICIAS
        );
    }

    #[test]
    fn test_inferencia_departamento() {
        assert_eq!(
            inferir_departamento_texto("Extorsión a transportistas en Trujillo", "", "RPP"),
            "La Libertad"
        );
        assert_eq!(
            inferir_departamento_texto("Corte de luz afecta Chimbote", "", "Andina"),
            "Áncash"
        );
        assert_eq!(
            inferir_departamento_texto("Aniego en Cusco paraliza tránsito", "", "Correo"),
            "Cusco"
        );
        assert_eq!(
            inferir_departamento_texto("Sedapal corta agua en San Juan de Lurigancho", "", "El Comercio"),
            "Lima"
        );
        assert_eq!(
            inferir_departamento_texto("Alerta por sicariato en Juliaca", "", "Los Andes"),
            "Puno"
        );
    }

    #[test]
    fn test_parseo_rss_xml_y_atom() {
        let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Google News</title>
          <item>
            <title>Policía desarticula banda de extorsión en Trujillo - El Comercio</title>
            <link>https://www.bing.com/news/apiclick.aspx?tid=1&amp;url=https%3A%2F%2Felcomercio.pe%2Ftrujillo-extorsion%3Futm_source%3Drss</link>
            <pubDate>Tue, 18 Aug 2026 15:30:00 GMT</pubDate>
            <description>&lt;p&gt;Operativo contra &lt;b&gt;cobro de cupo&lt;/b&gt; en La Libertad.&lt;/p&gt;</description>
            <source url="https://elcomercio.pe">El Comercio</source>
          </item>
        </channel></rss>"#;

        let items = parsear_rss_atom(rss, "Fallback", "rss", "q").expect("RSS válido");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].fuente, "El Comercio");
        assert_eq!(items[0].url, "https://elcomercio.pe/trujillo-extorsion");
        assert_eq!(items[0].fecha_pub, "2026-08-18");
        assert_eq!(items[0].snippet, "Operativo contra cobro de cupo en La Libertad.");

        let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <entry>
            <title>INEI presenta resultados ENAPRES 2026</title>
            <link rel="alternate" href="https://www.youtube.com/watch?v=abc123"/>
            <published>2026-09-02T14:00:00+00:00</published>
            <author><name>INEI Perú</name></author>
            <summary>Presentación oficial de indicadores de servicios básicos.</summary>
          </entry>
        </feed>"#;
        let aitems = parsear_rss_atom(atom, "YT", "rss", "yt").expect("Atom válido");
        assert_eq!(aitems.len(), 1);
        assert_eq!(aitems[0].fuente, "INEI Perú");
        assert_eq!(aitems[0].fecha_pub, "2026-09-02");
        assert_eq!(normalizar_fecha("15 de marzo de 2026").as_deref(), Some("2026-03-15"));
    }

    #[test]
    fn test_clustering_jaccard_y_offline_check() {
        let cfg = MonitoreoConfig::cargar(&ruta_monitoreo_cfg()).unwrap();
        let entradas = vec![
            NotaEntrada {
                titulo: "Policía captura banda de extorsión en Trujillo - El Comercio".into(),
                snippet: "Operativo contra cobro de cupo en La Libertad.".into(),
                url: "https://elcomercio.pe/nota-1".into(),
                fuente: "El Comercio".into(),
                fecha_pub: "2026-08-18".into(),
                area: Some("inseguridad".into()),
            },
            NotaEntrada {
                titulo: "Policía captura banda de extorsión en Trujillo - RPP".into(),
                snippet: "Detalles del operativo en La Libertad.".into(),
                url: "https://rpp.pe/nota-2".into(),
                fuente: "RPP".into(),
                fecha_pub: "2026-08-19".into(),
                area: Some("inseguridad".into()),
            },
            NotaEntrada {
                titulo: "Policía captura banda de extorsión en Trujillo - Gestión".into(),
                snippet: "Un mes después otro operativo.".into(),
                url: "https://gestion.pe/nota-3".into(),
                fuente: "Gestión".into(),
                fecha_pub: "2026-09-20".into(),
                area: Some("inseguridad".into()),
            },
        ];

        assert!(
            similitud_jaccard(&entradas[0].titulo, &entradas[1].titulo) >= UMBRAL_JACCARD
        );

        let (clas, clusters) = clasificar_lote(
            &entradas,
            Some("inseguridad"),
            &cfg.taxonomia,
            &cfg.taxonomia_inseguridad,
            &cfg.taxonomia_servicios,
        );
        assert_eq!(clas.len(), 3);
        let reclust = agrupar_jaccard(&clas, UMBRAL_JACCARD, DIAS_ECO);
        assert_eq!(clusters.len(), 2, "Dos ecos dentro de 14 días + 1 fuera de ventana");
        assert_eq!(reclust[0].total, 2);
        assert_eq!(reclust[1].total, 1);

        // Verificar offline-check con tokio
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (regs, res) = rt
            .block_on(ejecutar_recoleccion(&cfg, Some(&["oficial".into(), "rss".into()]), true))
            .expect("offline-check debe pasar sin red");
        assert_eq!(res.modo, "offline-check");
        assert_eq!(regs.len(), cfg.oficial.len());
    }

    #[test]
    fn test_archivar_mes_deduplica_y_comprime_gzip() {
        let base_tmp = std::env::temp_dir().join("enapres_collector_test_archivar");
        let _ = fs::remove_dir_all(&base_tmp);
        let in_dir = base_tmp.join("entrada");
        fs::create_dir_all(&in_dir).unwrap();

        let n1 = r#"{"dia":"2026-08-10","titulo":"Corte de agua en Lima","url":"https://rpp.pe/a?utm_source=x","fuente":"RPP"}
{"dia":"2026-08-10","titulo":"Corte de agua en Lima","url":"https://rpp.pe/a","fuente":"RPP"}
{"dia":"2026-08-15","titulo":"Extorsión en Trujillo","url":"https://elcomercio.pe/b","fuente":"El Comercio"}
{"dia":"2026-09-01","titulo":"Nota de otro mes","url":"https://andina.pe/c","fuente":"Andina"}"#;
        fs::write(in_dir.join("2026-08-10.jsonl"), n1).unwrap();

        let out_gz = base_tmp.join("salida/radar_2026-08.jsonl.gz");
        let res = archivar_mes(&in_dir, "2026-08", &out_gz).expect("archivar_mes OK");
        assert_eq!(res.registros_entrada, 3);
        assert_eq!(res.registros_unicos, 2);
        assert!(res.bytes_comprimidos > 0);

        let lines: Vec<String> = BufReader::new(GzDecoder::new(File::open(&out_gz).unwrap()))
            .lines()
            .map(|l| l.unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("2026-08-10"));
        assert!(lines[1].contains("2026-08-15"));

        let _ = fs::remove_dir_all(&base_tmp);
    }
}
