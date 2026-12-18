//! Empaquetado mensual inmutable (`.jsonl.gz`) para publicar en GitHub Releases
//! sin inflar el historial de `.git`.

use crate::clasificador::{canonicalizar_url, clave_dedup};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumenArchivoMensual {
    pub mes: String,
    pub archivos_leidos: usize,
    pub registros_entrada: usize,
    pub registros_unicos: usize,
    pub salida: String,
    pub bytes_comprimidos: u64,
}

/// Valida formato `YYYY-MM`.
pub fn validar_mes(mes: &str) -> Result<(), String> {
    let b = mes.as_bytes();
    if b.len() != 7
        || b[4] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
    {
        return Err(format!("Mes inválido '{mes}': se espera formato YYYY-MM"));
    }
    let m: u32 = mes[5..7].parse().unwrap_or(0);
    if !(1..=12).contains(&m) {
        return Err(format!("Mes fuera de rango (01..12): '{mes}'"));
    }
    Ok(())
}

/// Archiva todos los registros del mes `YYYY-MM` hallados en `entrada_dir` en un único
/// `.jsonl.gz` deduplicado, ordenado determinísticamente y escrito de forma atómica.
pub fn archivar_mes(
    entrada_dir: &Path,
    mes: &str,
    salida_gz: &Path,
) -> Result<ResumenArchivoMensual, String> {
    validar_mes(mes)?;
    if !entrada_dir.is_dir() {
        return Err(format!(
            "Directorio de entrada inexistente: {}",
            entrada_dir.display()
        ));
    }

    let mut candidatos = Vec::new();
    recolectar_archivos(entrada_dir, &mut candidatos)?;
    candidatos.sort();

    let mut archivos_leidos = 0usize;
    let mut registros_entrada = 0usize;
    let mut vistos = HashSet::new();
    let mut unicos: Vec<(String, String, Value)> = Vec::new();

    for path in candidatos {
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let es_gz = fname.ends_with(".jsonl.gz");
        let es_jsonl = fname.ends_with(".jsonl");
        let es_json = fname.ends_with(".json");
        if !(es_gz || es_jsonl || es_json) {
            continue;
        }
        // Si el nombre del archivo empieza por YYYY-MM y no coincide con `mes`, omitir rápido
        if fname.len() >= 7
            && fname.as_bytes()[4] == b'-'
            && fname.as_bytes()[0..4].iter().all(u8::is_ascii_digit)
            && !fname.starts_with(mes)
        {
            continue;
        }

        let items = leer_registros(&path, es_gz, es_json)?;
        let mut aporto = false;
        for mut v in items {
            let fecha = extraer_fecha(&v, fname);
            if !fecha.starts_with(mes) {
                continue;
            }
            aporto = true;
            registros_entrada += 1;

            if let Some(u) = v["url"].as_str() {
                let uc = canonicalizar_url(u);
                v["url"] = Value::String(uc);
            }
            if v.get("dia").is_none() || v["dia"].as_str().unwrap_or("").is_empty() {
                v["dia"] = Value::String(fecha.clone());
            }

            let titulo = v["titulo"].as_str().unwrap_or("");
            let fuente = v["fuente"].as_str().unwrap_or("");
            let url = v["url"].as_str().unwrap_or("");
            let clave = clave_dedup(titulo, fuente, url);
            if vistos.insert(clave) {
                unicos.push((fecha, titulo.to_string(), v));
            }
        }
        if aporto {
            archivos_leidos += 1;
        }
    }

    unicos.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    if let Some(parent) = salida_gz.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("Error creando carpeta salida: {e}"))?;
        }
    }

    let tmp = salida_gz.with_extension("jsonl.gz.tmp");
    {
        let f = File::create(&tmp).map_err(|e| format!("Error creando {}: {e}", tmp.display()))?;
        let mut gz = GzEncoder::new(f, Compression::best());
        for (_, _, v) in &unicos {
            let line = serde_json::to_string(v).map_err(|e| format!("Error serializando JSON: {e}"))?;
            writeln!(gz, "{line}").map_err(|e| format!("Error escribiendo gzip: {e}"))?;
        }
        gz.finish()
            .map_err(|e| format!("Error cerrando stream gzip: {e}"))?;
    }

    if salida_gz.exists() {
        fs::remove_file(salida_gz)
            .map_err(|e| format!("Error reemplazando {}: {e}", salida_gz.display()))?;
    }
    fs::rename(&tmp, salida_gz)
        .map_err(|e| format!("Error renombrando a {}: {e}", salida_gz.display()))?;

    let bytes = fs::metadata(salida_gz).map(|m| m.len()).unwrap_or(0);
    Ok(ResumenArchivoMensual {
        mes: mes.to_string(),
        archivos_leidos,
        registros_entrada,
        registros_unicos: unicos.len(),
        salida: salida_gz.display().to_string(),
        bytes_comprimidos: bytes,
    })
}

fn recolectar_archivos(dir: &Path, acc: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("Error leyendo {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        if p.is_dir() {
            recolectar_archivos(&p, acc)?;
        } else if p.is_file() {
            acc.push(p);
        }
    }
    Ok(())
}

fn leer_registros(path: &Path, es_gz: bool, es_json: bool) -> Result<Vec<Value>, String> {
    if es_json {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Error leyendo {}: {e}", path.display()))?;
        let v: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("JSON inválido {}: {e}", path.display()))?;
        if let Some(arr) = v.as_array() {
            return Ok(arr.clone());
        }
        for key in ["items", "noticias", "registros", "notas"] {
            if let Some(arr) = v[key].as_array() {
                return Ok(arr.clone());
            }
        }
        return Ok(Vec::new());
    }

    let f = File::open(path).map_err(|e| format!("Error abriendo {}: {e}", path.display()))?;
    let mut out = Vec::new();
    if es_gz {
        let reader = BufReader::new(GzDecoder::new(f));
        for line in reader.lines() {
            let line = line.map_err(|e| format!("Error leyendo gz {}: {e}", path.display()))?;
            let t = line.trim();
            if !t.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(t) {
                    out.push(v);
                }
            }
        }
    } else {
        let reader = BufReader::new(f);
        for line in reader.lines() {
            let line = line.map_err(|e| format!("Error leyendo jsonl {}: {e}", path.display()))?;
            let t = line.trim();
            if !t.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(t) {
                    out.push(v);
                }
            }
        }
    }
    Ok(out)
}

fn extraer_fecha(v: &Value, fname: &str) -> String {
    for k in ["dia", "fecha_pub", "fecha"] {
        if let Some(s) = v[k].as_str() {
            if s.len() >= 10 {
                return s[..10].to_string();
            }
            if s.len() >= 7 {
                return s[..7].to_string();
            }
        }
    }
    fname
        .strip_suffix(".jsonl.gz")
        .or_else(|| fname.strip_suffix(".jsonl"))
        .or_else(|| fname.strip_suffix(".json"))
        .unwrap_or("")
        .to_string()
}
