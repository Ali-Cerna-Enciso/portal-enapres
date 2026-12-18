//! `enapres-pack`: Empaquetador Rust del Portal Unificado ENAPRES.
//! Lee TODAS las bases en `bases/` y genera:
//!  - `web/js/wasm_bridge.js` (embebe `enapres_wasm.wasm` en base64 para `file://`)
//!  - `web/data/indicadores_pack.js` (99 core vigentes + CV/IC 95 % + cruces reales)
//!  - `web/api/v1/indicadores.json`, `catalogo.json`, `series/<IND-ID>.json`
//!  - `web/data/recursos_pack.js` (catálogo + libros + microdatos)
//!  - `web/data/radar_menciones.js`, `radar_noticias_idx.js` y `radar_noticias_<area>_<mes>.js`
//!  - `web/data/frecuencias/*.js` (col/2 comprimidos con gzip+base64, SIN `otros`!)
//!  - `web/data/search_index.js` (índice global cross-portal para `enapres-wasm`)
//! Valida automáticamente: 0 archivos `*otros*`, 0 archivos >= 25 MiB (límite Cloudflare Pages).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{FixedOffset, Utc};
use enapres_domain::{
    extraer_codigos_vars, inferir_departamento, SearchItem, FRECUENCIAS_ORDEN, GRUPOS_GEO,
    NIVELES_GEO, PRINCIPALES, PRINCIPALES_URBANOS,
};
use flate2::write::GzEncoder;
use flate2::Compression;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_CF_FILE_BYTES: u64 = 25 * 1024 * 1024;

/// Fecha del empaquetado en hora de Lima (UTC-5 todo el año, sin horario de verano),
/// la misma convención que usa enapres-collector para el corte de Radar Web.
fn hoy_lima() -> String {
    let lima = FixedOffset::west_opt(5 * 3600).expect("UTC-5");
    Utc::now().with_timezone(&lima).format("%Y-%m-%d").to_string()
}

fn main() {
    if let Err(e) = run() {
        eprintln!("[enapres-pack] ERROR: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let root = arg_val(&args, "--root")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let solo_radar = args.iter().any(|a| a == "--solo-radar");
    let con_api = args.iter().any(|a| a == "--con-api");
    let wasm_path = arg_val(&args, "--wasm")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/wasm32-unknown-unknown/release/enapres_wasm.wasm"));

    let bases = root.join("bases");
    let web = root.join("web");
    let data_dir = web.join("data");
    let frec_out = data_dir.join("frecuencias");
    let api_dir = web.join("api/v1");
    let api_series = api_dir.join("series");

    fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;

    if solo_radar {
        println!("[enapres-pack] Modo --solo-radar (para GitHub Actions / Release sin Frecuencias)");
        let radar_resumen = pack_radar(&bases.join("radar_web"), &data_dir)?;
        println!("[enapres-pack] Radar Web empaquetado OK: {radar_resumen}");
        return Ok(());
    }

    fs::create_dir_all(&frec_out).map_err(|e| e.to_string())?;
    if con_api {
        fs::create_dir_all(&api_series).map_err(|e| e.to_string())?;
    } else if web.join("api").exists() {
        fs::remove_dir_all(web.join("api")).map_err(|e| e.to_string())?;
    }

    println!("[enapres-pack] Raíz: {}", root.display());

    // 1. Generar wasm_bridge.js si existe el .wasm compilado
    build_wasm_bridge(&wasm_path, &web.join("js/wasm_bridge.js"))?;

    // 2. Empaquetar Frecuencias primero (sin otros) y recoger set de variables disponibles
    let (frec_vars_set, frec_search_items, frec_resumen) =
        pack_frecuencias(&bases.join("frecuencias"), &frec_out)?;

    // 3. Empaquetar Recursos (catálogo + libros + microdatos)
    let (rec_search_items, rec_resumen) =
        pack_recursos(&bases.join("radar_web"), &data_dir, con_api.then_some(api_dir.as_path()))?;

    // 4. Empaquetar Indicadores (con precisión CV/IC 95 % + cruces reales a Frecuencias/Recursos/Radar)
    let (ind_search_items, ind_resumen) = pack_indicadores(
        &bases.join("indicadores"),
        &data_dir,
        con_api.then_some(api_dir.as_path()),
        &frec_vars_set,
    )?;

    // 5. Empaquetar Radar Web (menciones + eco + noticias por mes)
    pack_radar(&bases.join("radar_web"), &data_dir)?;

    // 6. Índice global de búsqueda y resumen de novedades reales para Inicio
    let mut all_search: Vec<SearchItem> = Vec::new();
    all_search.extend(ind_search_items);
    all_search.extend(rec_search_items);
    all_search.extend(frec_search_items);
    let search_json = serde_json::to_vec(&all_search).map_err(|e| e.to_string())?;
    write_gz_js(
        &data_dir.join("search_index.js"),
        "window.__PORTAL_GZ__=window.__PORTAL_GZ__||{};window.__PORTAL_GZ__.search",
        &search_json,
    )?;

    let novedades = json!({
        "generado_en": hoy_lima(),
        "recursos": rec_resumen,
        "indicadores": ind_resumen,
        "frecuencias": frec_resumen,
    });
    let nov_js = format!(
        "window.__PORTAL_META__={};\n",
        serde_json::to_string(&novedades).map_err(|e| e.to_string())?
    );
    fs::write(data_dir.join("portal_meta.js"), nov_js).map_err(|e| e.to_string())?;

    // 7. Auditoría de seguridad y límites Cloudflare Pages
    auditar_salida(&web)?;
    println!("[enapres-pack] COMPLETADO OK (búsqueda global: {} ítems).", all_search.len());
    Ok(())
}

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn gzip_b64(raw: &[u8]) -> Result<String, String> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(raw).map_err(|e| e.to_string())?;
    let gz = enc.finish().map_err(|e| e.to_string())?;
    Ok(B64.encode(gz))
}

fn write_gz_js(path: &Path, lhs: &str, raw_json: &[u8]) -> Result<(usize, usize), String> {
    let b64 = gzip_b64(raw_json)?;
    let js = format!("{lhs}=\"{b64}\";\n");
    fs::write(path, &js).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok((raw_json.len(), js.len()))
}

// =========================================================================
// 1. Puente WASM embebido (100 % compatible con `file://` doble clic)
// =========================================================================

fn build_wasm_bridge(wasm_path: &Path, out_path: &Path) -> Result<(), String> {
    let wasm_b64 = if wasm_path.exists() {
        let bytes = fs::read(wasm_path)
            .map_err(|e| format!("No se pudo leer {}: {e}", wasm_path.display()))?;
        println!(
            "[enapres-pack] Embebiendo WASM: {} ({:.1} KB)",
            wasm_path.display(),
            bytes.len() as f64 / 1024.0
        );
        B64.encode(bytes)
    } else {
        println!(
            "[enapres-pack] Aviso: {} no encontrado aún; se genera puente con fallback DecompressionStream.",
            wasm_path.display()
        );
        String::new()
    };

    if let Some(p) = out_path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }

    let js = format!(
        r#"/* Generado por enapres-pack (Rust). Embebe enapres_wasm.wasm en base64 para funcionar por file:// y Cloudflare Pages. */
"use strict";
(function (global) {{
  var WASM_B64 = "{wasm_b64}";
  var enc = new TextEncoder();
  var dec = new TextDecoder("utf-8");

  function b64ToBytes(b64) {{
    var bin = atob(b64);
    var out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }}

  function unpackRes(ex, packed) {{
    var big = typeof packed === "bigint" ? packed : BigInt(packed);
    if (big === 0n) return null;
    var ptr = Number(big >> 32n);
    var len = Number(big & 0xffffffffn);
    var view = new Uint8Array(ex.memory.buffer, ptr, len);
    var copy = new Uint8Array(len);
    copy.set(view);
    ex.dealloc(ptr, len);
    return copy;
  }}

  function call1(ex, fnName, bytes) {{
    var ptr = ex.alloc(bytes.length);
    new Uint8Array(ex.memory.buffer, ptr, bytes.length).set(bytes);
    var packed = ex[fnName](ptr, bytes.length);
    ex.dealloc(ptr, bytes.length);
    return unpackRes(ex, packed);
  }}

  async function gunzipBrowser(bytes) {{
    var ds = new DecompressionStream("gzip");
    var stream = new Blob([bytes]).stream().pipeThrough(ds);
    var ab = await new Response(stream).arrayBuffer();
    return new Uint8Array(ab);
  }}

  var state = {{ engine: "init", exports: null }};

  var ready = (async function () {{
    if (WASM_B64 && typeof WebAssembly !== "undefined") {{
      try {{
        var wasmBytes = b64ToBytes(WASM_B64);
        var inst = await WebAssembly.instantiate(wasmBytes, {{}});
        state.exports = inst.instance.exports;
        state.engine = "rust-wasm";
        return api;
      }} catch (err) {{
        console.warn("[ENAPRES_WASM] Falló carga WASM, usando fallback navegador:", err);
      }}
    }}
    state.engine = "js-fallback";
    return api;
  }})();

  var api = {{
    ready: ready,
    engine: function () {{ return state.engine; }},
    decompressGzipBytes: async function (b64) {{
      await ready;
      var raw = b64ToBytes(b64);
      if (state.exports) {{
        var out = call1(state.exports, "wasm_decompress_gzip", raw);
        if (out) return out;
      }}
      return gunzipBrowser(raw);
    }},
    decompressJson: async function (b64) {{
      var bytes = await api.decompressGzipBytes(b64);
      return JSON.parse(dec.decode(bytes));
    }},
    decompressJsonSync: function (b64) {{
      if (!state.exports) return null;
      var raw = b64ToBytes(b64);
      var out = call1(state.exports, "wasm_decompress_gzip", raw);
      if (!out) return null;
      return JSON.parse(dec.decode(out));
    }},
    clusterJaccard: async function (items) {{
      await ready;
      if (state.exports) {{
        var payload = enc.encode(JSON.stringify(items));
        var out = call1(state.exports, "wasm_cluster_jaccard", payload);
        if (out) return JSON.parse(dec.decode(out));
      }}
      return items.map(function (_, i) {{ return [i]; }});
    }},
    searchGlobal: async function (indexItems, query, limit) {{
      await ready;
      if (state.exports) {{
        var idxB = enc.encode(JSON.stringify(indexItems));
        var qB = enc.encode(String(query || ""));
        var ex = state.exports;
        var p1 = ex.alloc(idxB.length);
        new Uint8Array(ex.memory.buffer, p1, idxB.length).set(idxB);
        var p2 = ex.alloc(qB.length);
        new Uint8Array(ex.memory.buffer, p2, qB.length).set(qB);
        var packed = ex.wasm_search_global(p1, idxB.length, p2, qB.length, limit || 25);
        ex.dealloc(p1, idxB.length);
        ex.dealloc(p2, qB.length);
        var out = unpackRes(ex, packed);
        if (out) return JSON.parse(dec.decode(out));
      }}
      return [];
    }},
    buildXlsx: async function (spec) {{
      await ready;
      if (!state.exports) throw new Error("El motor Rust-WASM es necesario para generar Excel .xlsx");
      var payload = enc.encode(JSON.stringify(spec));
      var out = call1(state.exports, "wasm_build_xlsx", payload);
      if (!out) throw new Error("Error generando archivo .xlsx en Rust-WASM");
      return out;
    }}
  }};

  global.ENAPRES_WASM = api;
}})(window);
"#
    );

    fs::write(out_path, js).map_err(|e| e.to_string())?;
    Ok(())
}

// =========================================================================
// 2. Empaquetado de Indicadores (SQLite + Precisión CV/IC 95 % + API JSON)
// =========================================================================

fn pack_indicadores(
    ind_dir: &Path,
    data_dir: &Path,
    api_dir: Option<&Path>,
    frec_vars_set: &HashSet<String>,
) -> Result<(Vec<SearchItem>, Value), String> {
    let db_path = ind_dir.join("enapres_indicadores.db");
    let prec_path = ind_dir.join("enapres_precision.db");

    let con = Connection::open(&db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;

    // Cargar precisión indexada por (serie_id, periodo_canon, nivel_geo, ambito, desagregacion)
    #[derive(Clone)]
    struct PrecRow {
        cv: Option<f64>,
        ic_inf: Option<f64>,
        ic_sup: Option<f64>,
        es_ref: i64,
    }
    let mut prec_map: HashMap<(String, String, String, String, String), PrecRow> = HashMap::new();
    if prec_path.exists() {
        let con_p = Connection::open(&prec_path).map_err(|e| e.to_string())?;
        let mut st = con_p
            .prepare(
                "SELECT serie_id, periodo_canon, nivel_geo, ambito, COALESCE(desagregacion,''),
                        cv, ic_inf, ic_sup, COALESCE(es_referencial,0)
                 FROM fact_precision",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    (
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ),
                    PrecRow {
                        cv: r.get(5)?,
                        ic_inf: r.get(6)?,
                        ic_sup: r.get(7)?,
                        es_ref: r.get(8)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (k, v) = r.map_err(|e| e.to_string())?;
            prec_map.entry(k).or_insert(v);
        }
    }

    // Core indicators
    let mut ind_rows: Vec<(String, String, String, String, String)> = Vec::new();
    {
        let mut st = con
            .prepare(
                "SELECT indicador_id, COALESCE(tema,''), COALESCE(nombre,''),
                        COALESCE(definicion,''), COALESCE(vars_microdato_2026,'')
                 FROM dim_indicadores WHERE es_core = 1 ORDER BY tema, nombre",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            ind_rows.push(r.map_err(|e| e.to_string())?);
        }
    }
    let ind_ids: HashSet<String> = ind_rows.iter().map(|r| r.0.clone()).collect();

    // Series vigentes con periodicidad válida
    let valid_freqs: HashSet<&str> = FRECUENCIAS_ORDEN.iter().map(|(k, _)| *k).collect();
    let mut series_rows: Vec<Vec<String>> = Vec::new();
    let mut series_validas: HashSet<String> = HashSet::new();
    {
        let mut st = con
            .prepare(
                "SELECT serie_id, indicador_id, COALESCE(periodicidad,''), COALESCE(universo,''),
                        COALESCE(unidad,''), COALESCE(version_metodologica,''),
                        COALESCE(periodo_inicio,''), COALESCE(periodo_fin,''),
                        COALESCE(estado_comparabilidad,'')
                 FROM dim_series ORDER BY serie_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(vec![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                ])
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let v = r.map_err(|e| e.to_string())?;
            if ind_ids.contains(&v[1]) && valid_freqs.contains(v[2].as_str()) {
                series_validas.insert(v[0].clone());
                series_rows.push(v);
            }
        }
    }

    // Fuentes
    let mut fuentes_all: HashMap<String, (String, String, String)> = HashMap::new();
    {
        let mut st = con
            .prepare(
                "SELECT fuente_id, COALESCE(familia,''), COALESCE(titulo,''), COALESCE(url_oficial,'')
                 FROM dim_fuentes",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ),
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (k, v) = r.map_err(|e| e.to_string())?;
            fuentes_all.insert(k, v);
        }
    }

    // Observaciones vigentes de indicadores core
    struct ObsRaw {
        indicador_id: String,
        serie_id: String,
        periodo_canon: String,
        periodo_etiqueta: String,
        nivel_geo: String,
        ambito: String,
        desagregacion: String,
        valor: f64,
        cv: Option<f64>,
        ic_inf: Option<f64>,
        ic_sup: Option<f64>,
        es_preliminar: i64,
        es_referencial: i64,
        fuente_id: String,
    }
    let mut obs_list: Vec<ObsRaw> = Vec::new();
    let mut used_series: HashSet<String> = HashSet::new();
    let mut used_inds: HashSet<String> = HashSet::new();
    let mut used_fuentes: BTreeSet<String> = BTreeSet::new();
    let mut periodos_map: BTreeMap<String, String> = BTreeMap::new();
    let mut ambitos_set: BTreeSet<String> = BTreeSet::new();
    let mut desags_set: BTreeSet<String> = BTreeSet::new();
    let mut n_con_prec = 0usize;

    {
        let mut st = con
            .prepare(
                "SELECT indicador_id, serie_id, periodo_tipo, periodo_canon, COALESCE(periodo_etiqueta,''),
                        COALESCE(nivel_geo,''), COALESCE(ambito,''), COALESCE(desagregacion,''),
                        valor, cv, ic_inf, ic_sup, COALESCE(es_preliminar,0),
                        COALESCE(es_referencial,0), COALESCE(fuente_id,'')
                 FROM fact_observaciones
                 WHERE es_vigente = 1 AND valor IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, f64>(8)?,
                    r.get::<_, Option<f64>>(9)?,
                    r.get::<_, Option<f64>>(10)?,
                    r.get::<_, Option<f64>>(11)?,
                    r.get::<_, i64>(12)?,
                    r.get::<_, i64>(13)?,
                    r.get::<_, String>(14)?,
                ))
            })
            .map_err(|e| e.to_string())?;

        for r in rows {
            let (iid, sid, ptipo, pcan, petiq, ngeo, amb, des, val, mut cv, mut inf, mut sup, prem, mut refr, fid) =
                r.map_err(|e| e.to_string())?;
            if !ind_ids.contains(&iid)
                || !series_validas.contains(&sid)
                || !valid_freqs.contains(ptipo.as_str())
                || !NIVELES_GEO.contains(&ngeo.as_str())
            {
                continue;
            }
            if let Some(p) = prec_map.get(&(
                sid.clone(),
                pcan.clone(),
                ngeo.clone(),
                amb.clone(),
                des.clone(),
            )) {
                if p.cv.is_some() {
                    cv = p.cv;
                }
                if p.ic_inf.is_some() {
                    inf = p.ic_inf;
                }
                if p.ic_sup.is_some() {
                    sup = p.ic_sup;
                }
                if p.es_ref > refr {
                    refr = p.es_ref;
                }
            }
            if cv.is_some() || inf.is_some() {
                n_con_prec += 1;
            }
            used_series.insert(sid.clone());
            used_inds.insert(iid.clone());
            used_fuentes.insert(fid.clone());
            periodos_map.entry(pcan.clone()).or_insert(petiq.clone());
            ambitos_set.insert(amb.clone());
            desags_set.insert(des.clone());
            obs_list.push(ObsRaw {
                indicador_id: iid,
                serie_id: sid,
                periodo_canon: pcan,
                periodo_etiqueta: petiq,
                nivel_geo: ngeo,
                ambito: amb,
                desagregacion: des,
                valor: val,
                cv,
                ic_inf: inf,
                ic_sup: sup,
                es_preliminar: prem,
                es_referencial: refr,
                fuente_id: fid,
            });
        }
    }

    series_rows.retain(|s| used_series.contains(&s[0]));
    ind_rows.retain(|r| used_inds.contains(&r.0));

    // Categorías por serie (misma lógica que indicadores.py)
    let mut serie_desags: HashMap<String, (bool, HashMap<String, (f64, usize)>)> = HashMap::new();
    for o in &obs_list {
        let entry = serie_desags
            .entry(o.serie_id.clone())
            .or_insert_with(|| (false, HashMap::new()));
        if o.desagregacion.is_empty() {
            entry.0 = true;
        } else {
            let e = entry.1.entry(o.desagregacion.clone()).or_insert((0.0, 0));
            e.0 += o.valor;
            e.1 += 1;
        }
    }
    let mut categorias_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sid, (has_total, by_cat)) in serie_desags {
        if has_total {
            categorias_map.insert(sid, Vec::new());
        } else {
            let mut v: Vec<(String, f64)> = by_cat
                .into_iter()
                .map(|(k, (s, c))| (k, s / c as f64))
                .collect();
            v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            categorias_map.insert(sid, v.into_iter().map(|(k, _)| k).collect());
        }
    }

    // Diccionarios de índices compactos
    let periodos: Vec<Vec<String>> = periodos_map
        .iter()
        .map(|(k, v)| vec![k.clone(), v.clone()])
        .collect();
    let idx_periodo: HashMap<String, usize> = periodos
        .iter()
        .enumerate()
        .map(|(i, p)| (p[0].clone(), i))
        .collect();

    let fuentes: Vec<Vec<String>> = used_fuentes
        .iter()
        .map(|fid| {
            let (fam, tit, url) = fuentes_all
                .get(fid)
                .cloned()
                .unwrap_or_else(|| (String::new(), fid.clone(), String::new()));
            vec![fid.clone(), fam, tit, url]
        })
        .collect();
    let idx_fuente: HashMap<String, usize> = fuentes
        .iter()
        .enumerate()
        .map(|(i, f)| (f[0].clone(), i))
        .collect();

    let ambitos: Vec<String> = ambitos_set.into_iter().collect();
    let idx_ambito: HashMap<String, usize> = ambitos
        .iter()
        .enumerate()
        .map(|(i, a)| (a.clone(), i))
        .collect();

    let desags: Vec<String> = desags_set.into_iter().collect();
    let idx_desag: HashMap<String, usize> = desags
        .iter()
        .enumerate()
        .map(|(i, d)| (d.clone(), i))
        .collect();

    let niveles: Vec<&str> = NIVELES_GEO.to_vec();
    let idx_nivel: HashMap<&str, usize> = niveles
        .iter()
        .enumerate()
        .map(|(i, n)| (*n, i))
        .collect();

    let idx_serie: HashMap<String, usize> = series_rows
        .iter()
        .enumerate()
        .map(|(i, s)| (s[0].clone(), i))
        .collect();

    // Cruces reales por indicador: variables en Frecuencias, libro en Recursos, área en Radar Web
    let mut ind_payload: Vec<Value> = Vec::new();
    let mut search_items: Vec<SearchItem> = Vec::new();
    for (iid, tema, nombre, def, vars_raw) in &ind_rows {
        let codes = extraer_codigos_vars(vars_raw);
        let frec_match: Vec<String> = codes
            .iter()
            .filter(|c| {
                frec_vars_set.contains(*c)
                    || frec_vars_set.iter().any(|fv| fv.starts_with(&format!("{c}_")))
            })
            .cloned()
            .collect();
        let primer_var = frec_match
            .first()
            .cloned()
            .or_else(|| codes.first().cloned())
            .unwrap_or_default();
        let tema_l = enapres_domain::norm_es(tema);
        let libro_rec = if tema_l.contains("seguridad ciudadana") || tema_l.contains("victim") {
            "seg-sem"
        } else if tema_l.contains("agua")
            || tema_l.contains("saneamiento")
            || tema_l.contains("servicios")
            || tema_l.contains("electr")
            || tema_l.contains("residuo")
        {
            "serv-sem"
        } else {
            "enapres-anual"
        };
        let radar_area = if tema_l.contains("seguridad ciudadana") || tema_l.contains("victim") {
            "inseguridad"
        } else if tema_l.contains("agua")
            || tema_l.contains("saneamiento")
            || tema_l.contains("servicios")
            || tema_l.contains("electr")
            || tema_l.contains("residuo")
        {
            "servicios"
        } else {
            "menciones"
        };
        ind_payload.push(json!([
            iid, tema, nombre, def, vars_raw, primer_var, libro_rec, radar_area
        ]));
        search_items.push(SearchItem {
            kind: "indicador".into(),
            id: iid.clone(),
            title: nombre.clone(),
            subtitle: format!("Indicadores · {tema}"),
            route: format!("indicadores/{iid}"),
        });
    }

    // Agrupar observaciones por indicador
    let mut obs_by_ind: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut api_by_ind: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for o in &obs_list {
        let round1 = |v: f64| (v * 10.0).round() / 10.0;
        let round2 = |v: Option<f64>| v.map(|x| (x * 100.0).round() / 100.0);
        let row = json!([
            idx_serie[&o.serie_id],
            idx_periodo[&o.periodo_canon],
            idx_ambito[&o.ambito],
            idx_desag[&o.desagregacion],
            idx_nivel[o.nivel_geo.as_str()],
            o.es_preliminar,
            o.es_referencial,
            idx_fuente[&o.fuente_id],
            round1(o.valor),
            round2(o.cv),
            round2(o.ic_inf),
            round2(o.ic_sup),
        ]);
        obs_by_ind.entry(o.indicador_id.clone()).or_default().push(row);

        api_by_ind.entry(o.indicador_id.clone()).or_default().push(json!({
            "serie_id": o.serie_id,
            "periodo": o.periodo_canon,
            "etiqueta": o.periodo_etiqueta,
            "nivel_geo": o.nivel_geo,
            "ambito": o.ambito,
            "desagregacion": o.desagregacion,
            "valor": round1(o.valor),
            "cv": round2(o.cv),
            "ic_inf": round2(o.ic_inf),
            "ic_sup": round2(o.ic_sup),
            "preliminar": o.es_preliminar == 1,
            "referencial": o.es_referencial == 1,
            "fuente_id": o.fuente_id,
        }));
    }

    let meta = json!({
        "frecuencias": FRECUENCIAS_ORDEN.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "gruposGeo": GRUPOS_GEO.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "nivelesGeo": NIVELES_GEO,
        "principales": PRINCIPALES,
        "principalesUrbanos": PRINCIPALES_URBANOS,
        "avisos": {
            "TRAMO_UNICO_NO_EMPALMAR_FUERA_DE_SERIE": "Esta serie es un tramo aparte: no se une con la serie anual ni con otras versiones.",
            "COMPARABLE_CON_CAUTELA_QUIEBRE_2024": "Desde 2024 cambia el método de esta serie: comparar con cuidado contra los años anteriores."
        },
        "versiones": {
            "ESTANDAR": "estándar",
            "CON_TENTATIVA_2024+": "con tentativa de extorsión desde 2024",
            "PpR_OFICIAL": "PpR oficial",
            "SERIE_SEMESTRAL_URBANA": "nacional urbano",
            "PRINCIPALES_CIUDADES_2011_2013": "solo principales ciudades",
            "DEF_PREVIA_2022_2024": "definición anterior",
            "NUEVA_DEF_2025+": "definición 2025",
            "PCT_VICTIMAS_2025+": "porcentaje",
            "TASA_X100_HAB": "tasa por 100 habitantes",
            "HOGARES_ANIO_MOVIL_2026": "hogares",
            "POBLACION_INEI_MVCS_2023": "población",
            "SIRTOD_PRE2014": "serie previa 2010–2013 (SIRTOD)",
            "SIRTOD_PRE2015": "serie previa hasta 2014 (SIRTOD)",
            "SIRTOD_PRE2017": "serie previa hasta 2016 (SIRTOD)"
        }
    });

    let payload = json!({
        "meta": meta,
        "indicadores": ind_payload,
        "series": series_rows,
        "fuentes": fuentes,
        "periodos": periodos,
        "ambitos": ambitos,
        "desags": desags,
        "niveles": niveles,
        "categorias": categorias_map,
        "obs": obs_by_ind,
    });

    let raw_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let (raw_len, gz_len) = write_gz_js(
        &data_dir.join("indicadores_pack.js"),
        "window.__PORTAL_GZ__=window.__PORTAL_GZ__||{};window.__PORTAL_GZ__.indicadores",
        &raw_bytes,
    )?;

    // API estática v1 (opcional con --con-api; desactivada por defecto)
    if let Some(api_d) = api_dir {
        let api_cat = json!({
            "version": "1.0",
            "fuente": "INEI - ENAPRES (cifras oficiales publicadas)",
            "n_indicadores": ind_rows.len(),
            "n_series": series_rows.len(),
            "n_observaciones": obs_list.len(),
            "n_con_precision": n_con_prec,
            "indicadores": ind_rows.iter().map(|r| json!({
                "id": r.0, "tema": r.1, "nombre": r.2, "vars_microdato_2026": r.4,
                "endpoint": format!("series/{}.json", r.0)
            })).collect::<Vec<_>>()
        });
        fs::write(
            api_d.join("indicadores.json"),
            serde_json::to_string(&api_cat).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;

        for (iid, rows) in &api_by_ind {
            let doc = json!({ "indicador_id": iid, "observaciones": rows });
            fs::write(
                api_d.join("series").join(format!("{iid}.json")),
                serde_json::to_string(&doc).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }
    }

    let ultimo_periodo = periodos
        .last()
        .and_then(|p| p.get(1))
        .cloned()
        .unwrap_or_default();
    println!(
        "[enapres-pack] Indicadores: {} core, {} series, {} obs ({} con CV/IC) · {:.1} KB -> {:.1} KB gz.js",
        ind_rows.len(),
        series_rows.len(),
        obs_list.len(),
        n_con_prec,
        raw_len as f64 / 1024.0,
        gz_len as f64 / 1024.0
    );

    Ok((
        search_items,
        json!({
            "n_indicadores": ind_rows.len(),
            "n_series": series_rows.len(),
            "n_obs": obs_list.len(),
            "n_precision": n_con_prec,
            "ultimo_periodo": ultimo_periodo,
        }),
    ))
}

// =========================================================================
// 3. Empaquetado de Recursos (Catálogo oficial + Microdatos INEI)
// =========================================================================

fn pack_recursos(
    radar_dir: &Path,
    data_dir: &Path,
    api_dir: Option<&Path>,
) -> Result<(Vec<SearchItem>, Value), String> {
    let data_v: Value = read_json(&radar_dir.join("data.json"))?;
    let mut libros_v: Value = read_json(&radar_dir.join("libros.json"))?;
    let micro_v: Value = read_json(&radar_dir.join("microdatos.json"))?;

    // Ajustar rutas de portadas de "img/..." a "assets/img/..."
    if let Some(arr) = libros_v.get_mut("libros").and_then(|v| v.as_array_mut()) {
        for libro in arr {
            if let Some(p) = libro.get("portada").and_then(|v| v.as_str()) {
                let fname = Path::new(p)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(p);
                libro["portada"] = json!(format!("assets/img/{fname}"));
            }
        }
    }

    let mut search_items = Vec::new();
    let mut ultimo_titulo = String::new();
    let mut ultima_fecha = String::new();
    let n_items = data_v.as_array().map(|a| a.len()).unwrap_or(0);
    if let Some(arr) = data_v.as_array() {
        if let Some(first) = arr.first() {
            ultimo_titulo = first["t"].as_str().unwrap_or("").to_string();
            ultima_fecha = first["f"].as_str().unwrap_or("").to_string();
        }
        for (i, d) in arr.iter().enumerate() {
            let t = d["t"].as_str().unwrap_or("");
            let g = d["g"].as_str().unwrap_or("Productos");
            let f = d["f"].as_str().unwrap_or("");
            search_items.push(SearchItem {
                kind: "recurso".into(),
                id: format!("REC-{i:03}"),
                title: t.to_string(),
                subtitle: format!("Productos · {g} · {f}"),
                // recursos.js resuelve el libro con sus reglas y resalta la publicación.
                route: format!("productos/item/{i}"),
            });
        }
    }

    let pack = json!({
        "data": data_v,
        "libros": libros_v,
        "microdatos": micro_v,
    });
    let raw = serde_json::to_vec(&pack).map_err(|e| e.to_string())?;
    let (raw_len, gz_len) = write_gz_js(
        &data_dir.join("recursos_pack.js"),
        "window.__PORTAL_GZ__=window.__PORTAL_GZ__||{};window.__PORTAL_GZ__.recursos",
        &raw,
    )?;

    if let Some(api_d) = api_dir {
        fs::write(
            api_d.join("catalogo.json"),
            serde_json::to_string(&pack).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    }

    println!(
        "[enapres-pack] Recursos: {} productos + microdatos · {:.1} KB -> {:.1} KB gz.js",
        n_items,
        raw_len as f64 / 1024.0,
        gz_len as f64 / 1024.0
    );
    Ok((
        search_items,
        json!({
            "n_productos": n_items,
            "ultimo_titulo": ultimo_titulo,
            "ultima_fecha": ultima_fecha,
        }),
    ))
}

// =========================================================================
// 4. Empaquetado de Radar Web (Menciones + Eco + Noticias por mes)
// =========================================================================

fn pack_radar(radar_dir: &Path, data_dir: &Path) -> Result<Value, String> {
    let menciones_v: Value = read_json(&radar_dir.join("menciones.json"))?;
    let catalogo_v: Value = read_json(&radar_dir.join("catalogo.json"))?;
    let indice_v: Value = read_json(&radar_dir.join("indice.json"))?;

    let actualizado = menciones_v["actualizado"]
        .as_str()
        .or_else(|| indice_v["actualizado"].as_str())
        .unwrap_or("2026-12-15")
        .to_string();

    // El archivo interno (bases/radar_web/archivo) mezcla todo lo recolectado, no solo menciones
    // ENAPRES: queda para el cierre mensual en GitHub y no se empaqueta para la web.
    let menc_pack = json!({
        "actualizado": actualizado,
        "items": menciones_v["items"],
        "catalogo": catalogo_v,
    });
    let (m_raw, m_gz) = write_gz_js(
        &data_dir.join("radar_menciones.js"),
        "window.__PORTAL_GZ__=window.__PORTAL_GZ__||{};window.__PORTAL_GZ__.radar_menciones",
        &serde_json::to_vec(&menc_pack).map_err(|e| e.to_string())?,
    )?;

    // Noticias mensuales (inseguridad y servicios), empaquetadas 1 archivo gz.js por (área, mes)
    let mut idx_meses: Map<String, Value> = Map::new();
    let mut total_noticias = 0usize;
    let mut ultimo_mes = String::new();

    for (area, pref) in [("inseguridad", "ins"), ("servicios", "ser")] {
        let dir = radar_dir.join("noticias").join(area);
        let mut meses_meta: Vec<Value> = Vec::new();
        if dir.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&dir)
                .map_err(|e| e.to_string())?
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
                .collect();
            files.sort();
            files.reverse(); // más reciente primero
            for fpath in files {
                let mes = fpath
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                let doc: Value = read_json(&fpath)?;
                let mut compact_items: Vec<Value> = Vec::new();
                if let Some(items) = doc["items"].as_array() {
                    for it in items {
                        if it["descartar"].as_bool().unwrap_or(false) {
                            continue;
                        }
                        let mut deptos: Vec<&str> = Vec::new();
                        if let Some(ubs) = it["ubigeo"].as_array() {
                            for u in ubs {
                                if let Some(s) = u.as_str() {
                                    let d = inferir_departamento(s);
                                    if !deptos.contains(&d) {
                                        deptos.push(d);
                                    }
                                }
                            }
                        }
                        compact_items.push(json!({
                            "titulo": it["titulo"].as_str().unwrap_or(""),
                            "url": it["url"].as_str().unwrap_or(""),
                            "fuente": it["fuente"].as_str().unwrap_or(""),
                            "tipo_fuente": it["tipo_fuente"].as_str().unwrap_or("Noticias/reportes"),
                            "colector": it["colector"].as_str().unwrap_or(""),
                            "fecha_pub": it["fecha_pub"].as_str().unwrap_or(""),
                            "snippet": it["snippet"].as_str().unwrap_or(""),
                            "temas": it["temas"],
                            "deptos": deptos,
                        }));
                    }
                }
                let n = compact_items.len();
                total_noticias += n;
                if mes > ultimo_mes {
                    ultimo_mes = mes.clone();
                }
                let out_name = format!("radar_noticias_{pref}_{mes}.js");
                let lhs = format!(
                    "window.__RADAR_NOT_GZ__=window.__RADAR_NOT_GZ__||{{}};window.__RADAR_NOT_GZ__[\"{area}:{mes}\"]"
                );
                let month_payload = json!({
                    "area": area,
                    "mes": mes,
                    "actualizado": doc["actualizado"].as_str().unwrap_or(&actualizado),
                    "items": compact_items,
                });
                write_gz_js(
                    &data_dir.join(&out_name),
                    &lhs,
                    &serde_json::to_vec(&month_payload).map_err(|e| e.to_string())?,
                )?;
                meses_meta.push(json!({
                    "mes": mes,
                    "n": n,
                    "archivo": format!("data/{out_name}"),
                }));
            }
        }
        idx_meses.insert(area.to_string(), Value::Array(meses_meta));
    }

    let resumen = json!({
        "actualizado": actualizado,
        "n_menciones": menciones_v["items"].as_array().map(|a| a.len()).unwrap_or(0),
        "n_noticias": total_noticias,
        "ultimo_mes": ultimo_mes,
    });
    // El resumen viaja en el índice porque en producción este archivo llega del Release de
    // GitHub 4 veces al día; portal_meta.js solo cambia al publicar desde la PC.
    let idx_js = format!(
        "window.__RADAR_IDX__={};\n",
        serde_json::to_string(&json!({
            "actualizado": actualizado,
            "resumen": resumen,
            "areas": idx_meses,
        }))
        .map_err(|e| e.to_string())?
    );
    fs::write(data_dir.join("radar_noticias_idx.js"), idx_js).map_err(|e| e.to_string())?;

    println!(
        "[enapres-pack] Radar Web: {} menciones ({:.1}->{:.1} KB), {} noticias en 2 áreas",
        menciones_v["items"].as_array().map(|a| a.len()).unwrap_or(0),
        m_raw as f64 / 1024.0,
        m_gz as f64 / 1024.0,
        total_noticias
    );

    Ok(resumen)
}

// =========================================================================
// 5. Empaquetado de Frecuencias (comprime col/2 a gzip+b64 y EXCLUYE "otros")
// =========================================================================

fn pack_frecuencias(
    frec_dir: &Path,
    frec_out: &Path,
) -> Result<(HashSet<String>, Vec<SearchItem>, Value), String> {
    let ref_dir = frec_dir.join("app_data_ref");
    let mut vars_set: HashSet<String> = HashSet::new();
    let mut search_items: Vec<SearchItem> = Vec::new();
    let mut total_raw = 0usize;
    let mut total_gz = 0usize;
    let mut n_caps = 0usize;

    // Limpiar posibles sobrantes
    for entry in fs::read_dir(&ref_dir).map_err(|e| format!("read {}: {e}", ref_dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        // Regla #1: NUNCA incluir "otros" ni "progreso"
        if fname.to_lowercase().contains("otros") || fname == "data_progreso.js" {
            continue;
        }
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        total_raw += content.len();

        // Extraer índice de variables para cruces y búsqueda global
        if fname == "data_index.js" {
            if let Some(json_str) = extract_rhs_json(&content, "window.VARS") {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(json_str) {
                    for v in arr {
                        let excluido = v["excluido"].as_bool().unwrap_or(false);
                        if let Some(var_name) = v["variable"].as_str() {
                            vars_set.insert(var_name.to_uppercase());
                            if !excluido {
                                let cap = v["capitulo"].as_str().unwrap_or("");
                                let etiq = v["etiqueta"].as_str().unwrap_or("");
                                search_items.push(SearchItem {
                                    kind: "frecuencia".into(),
                                    id: var_name.to_string(),
                                    title: format!("{var_name} · {etiq}"),
                                    subtitle: format!("Frecuencias · {cap}"),
                                    route: format!("frecuencias/{var_name}"),
                                });
                            }
                        }
                    }
                }
            }
            fs::write(frec_out.join(fname), &content).map_err(|e| e.to_string())?;
            total_gz += content.len();
            continue;
        }

        // Archivos pequeños de índice/metadatos se copian directo
        if matches!(
            fname,
            "data_meta.js" | "data_caratula_idx.js" | "data_captura_idx.js" | "data_sm_idx.js" | "data_cambios.js"
        ) {
            fs::write(frec_out.join(fname), &content).map_err(|e| e.to_string())?;
            total_gz += content.len();
            continue;
        }

        // Capítulos pesados (data_<CAP>.js, data_<CAP>_captura.js y data_<CAP>_sm.js) -> gzip + base64 decodificado en WASM!
        if let Some((kind, label, json_payload)) = extract_freq_chapter(&content) {
            let lhs = match kind {
                FreqKind::Captura => {
                    format!("window.__FREQC_GZ__=window.__FREQC_GZ__||{{}};window.__FREQC_GZ__[\"{label}\"]")
                }
                FreqKind::Sobremuestra => {
                    format!("window.__FREQSM_GZ__=window.__FREQSM_GZ__||{{}};window.__FREQSM_GZ__[\"{label}\"]")
                }
                FreqKind::Publicado => {
                    format!("window.__FREQ_GZ__=window.__FREQ_GZ__||{{}};window.__FREQ_GZ__[\"{label}\"]")
                }
            };
            let (_, out_len) = write_gz_js(&frec_out.join(fname), &lhs, json_payload.as_bytes())?;
            total_gz += out_len;
            n_caps += 1;
        } else {
            fs::write(frec_out.join(fname), &content).map_err(|e| e.to_string())?;
            total_gz += content.len();
        }
    }

    // Leer corte actualizado desde frecuencias.sqlite
    let db_path = frec_dir.join("frecuencias.sqlite");
    let mut corte = String::from("2025–2026");
    if db_path.exists() {
        if let Ok(con) = Connection::open(&db_path) {
            if let Ok(v) = con.query_row(
                "SELECT valor FROM meta_sistema WHERE clave = 'actualizado_en'",
                [],
                |r| r.get::<_, String>(0),
            ) {
                corte = v;
            }
        }
    }

    let n_vars = vars_set.len();
    println!(
        "[enapres-pack] Frecuencias (SIN otros): {} capítulos comprimidos, {} variables · {:.2} MB -> {:.2} MB ({:.0}% reducción)",
        n_caps,
        n_vars,
        total_raw as f64 / (1024.0 * 1024.0),
        total_gz as f64 / (1024.0 * 1024.0),
        100.0 * (1.0 - total_gz as f64 / total_raw.max(1) as f64)
    );

    Ok((
        vars_set,
        search_items,
        json!({
            "actualizado_en": corte,
            "n_variables": n_vars,
            "n_capitulos_gz": n_caps,
            "mb_original": ((total_raw as f64 / (1024.0 * 1024.0)) * 100.0).round() / 100.0,
            "mb_comprimido": ((total_gz as f64 / (1024.0 * 1024.0)) * 100.0).round() / 100.0,
        }),
    ))
}

fn extract_rhs_json<'a>(content: &'a str, marker: &str) -> Option<&'a str> {
    let pos = content.find(marker)?;
    let rest = &content[pos + marker.len()..];
    let eq = rest.find('=')?;
    let body = rest[eq + 1..].trim();
    let body = body.strip_suffix(';').unwrap_or(body).trim();
    Some(body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FreqKind {
    Publicado,
    Captura,
    Sobremuestra,
}

fn extract_freq_chapter(content: &str) -> Option<(FreqKind, String, &str)> {
    let (kind, prefix) = if let Some(p) = content.find("window.FREQSM[\"") {
        (FreqKind::Sobremuestra, p + "window.FREQSM[\"".len())
    } else if let Some(p) = content.find("window.FREQC[\"") {
        (FreqKind::Captura, p + "window.FREQC[\"".len())
    } else if let Some(p) = content.find("window.FREQ[\"") {
        (FreqKind::Publicado, p + "window.FREQ[\"".len())
    } else {
        return None;
    };
    let rest = &content[prefix..];
    let end_label = rest.find("\"]")?;
    let label = rest[..end_label].to_string();
    let after = &rest[end_label + 2..];
    let eq = after.find('=')?;
    let body = after[eq + 1..].trim();
    let body = body.strip_suffix(';').unwrap_or(body).trim();
    Some((kind, label, body))
}

fn read_json(path: &Path) -> Result<Value, String> {
    let txt = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&txt).map_err(|e| format!("json {}: {e}", path.display()))
}

// =========================================================================
// 6. Auditoría estricta (0 archivos *otros*, todos < 25 MiB, sin .sqlite/.sav)
// =========================================================================

fn auditar_salida(web_dir: &Path) -> Result<(), String> {
    let mut stack = vec![web_dir.to_path_buf()];
    let mut n_files = 0usize;
    let mut total_bytes = 0u64;
    let mut max_file: (String, u64) = (String::new(), 0);

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let p = entry.map_err(|e| e.to_string())?.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if name.contains("otros") {
                return Err(format!("PROHIBIDO: se encontró archivo 'otros' en web/: {}", p.display()));
            }
            if name.ends_with(".sqlite") || name.ends_with(".db") || name.ends_with(".sav") || name.ends_with(".rds") {
                return Err(format!("PROHIBIDO: base cruda en web/: {}", p.display()));
            }
            let sz = fs::metadata(&p).map_err(|e| e.to_string())?.len();
            if sz >= MAX_CF_FILE_BYTES {
                return Err(format!(
                    "PROHIBIDO: {} supera 25 MiB ({:.2} MiB)",
                    p.display(),
                    sz as f64 / (1024.0 * 1024.0)
                ));
            }
            if sz > max_file.1 {
                max_file = (p.display().to_string(), sz);
            }
            n_files += 1;
            total_bytes += sz;
        }
    }
    println!(
        "[enapres-pack] Auditoría Cloudflare OK: {} archivos, total {:.2} MB, mayor archivo: {:.2} MB ({})",
        n_files,
        total_bytes as f64 / (1024.0 * 1024.0),
        max_file.1 as f64 / (1024.0 * 1024.0),
        max_file.0
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_freq_handles_publicado_captura_y_sobremuestra() {
        let pub_js = r#"window.FREQ = window.FREQ || {}; window.FREQ["CAP100"] = {"n":1};"#;
        let cap_js = r#"window.FREQC = window.FREQC || {}; window.FREQC["CAP100"] = {"n":2};"#;
        let sm_js  = r#"window.FREQSM = window.FREQSM || {}; window.FREQSM["CAP400VIC"] = {"n":3};"#;

        assert_eq!(
            extract_freq_chapter(pub_js),
            Some((FreqKind::Publicado, "CAP100".to_string(), r#"{"n":1}"#))
        );
        assert_eq!(
            extract_freq_chapter(cap_js),
            Some((FreqKind::Captura, "CAP100".to_string(), r#"{"n":2}"#))
        );
        assert_eq!(
            extract_freq_chapter(sm_js),
            Some((FreqKind::Sobremuestra, "CAP400VIC".to_string(), r#"{"n":3}"#))
        );
    }
}
