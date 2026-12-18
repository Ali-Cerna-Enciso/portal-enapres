//! Carga de configuración desde `monitoreo_cfg/` (`fuentes/`, `keywords/`, `queries/`).

use enapres_domain::norm_es;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedFuente {
    pub nombre: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MedioWatchlist {
    pub dominio: String,
    pub nombre: String,
    pub nota: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediosConfig {
    pub prensa: Vec<MedioWatchlist>,
    pub redes: Vec<MedioWatchlist>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaxonomiaEnapres {
    pub anclas: Vec<String>,
    pub temas: Vec<(String, String)>, // (termino_norm, categoria)
    pub exclusiones: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaxonomiaArea {
    pub anclas: Vec<(String, String)>, // (termino_norm, categoria)
    pub temas: Vec<(String, String)>,
    pub exclusiones: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotaOficial {
    pub fecha_pub: String,
    pub fuente: String,
    pub titulo: String,
    pub snippet: String,
    pub url: String,
    pub query: String,
    pub score: u32,
    pub temas: Vec<String>,
    pub alerta_ruido: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MonitoreoConfig {
    pub taxonomia: TaxonomiaEnapres,
    pub taxonomia_inseguridad: TaxonomiaArea,
    pub taxonomia_servicios: TaxonomiaArea,
    pub feeds: Vec<FeedFuente>,
    pub medios: MediosConfig,
    pub oficial: Vec<NotaOficial>,
    pub queries_enapres: Vec<String>,
    pub queries_inseguridad: Vec<String>,
    pub queries_servicios: Vec<String>,
}

impl MonitoreoConfig {
    /// Carga toda la configuración disponible desde el directorio `monitoreo_cfg/`.
    pub fn cargar(dir: &Path) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!(
                "Directorio de configuración inexistente: {}",
                dir.display()
            ));
        }
        let tax_path = dir.join("keywords/taxonomia.csv");
        let taxonomia = if tax_path.is_file() {
            cargar_taxonomia_enapres(&tax_path)?
        } else {
            TaxonomiaEnapres::default()
        };

        let tax_inseg_path = dir.join("keywords/taxonomia_inseguridad.csv");
        let taxonomia_inseguridad = if tax_inseg_path.is_file() {
            cargar_taxonomia_area(&tax_inseg_path)?
        } else {
            TaxonomiaArea::default()
        };

        let tax_serv_path = dir.join("keywords/taxonomia_servicios.csv");
        let taxonomia_servicios = if tax_serv_path.is_file() {
            cargar_taxonomia_area(&tax_serv_path)?
        } else {
            TaxonomiaArea::default()
        };

        let feeds_path = dir.join("fuentes/feeds.txt");
        let feeds = if feeds_path.is_file() {
            cargar_feeds(&feeds_path)?
        } else {
            Vec::new()
        };

        let medios_path = dir.join("fuentes/medios.txt");
        let medios = if medios_path.is_file() {
            cargar_medios(&medios_path)?
        } else {
            MediosConfig::default()
        };

        let oficial_path = dir.join("fuentes/oficial.csv");
        let oficial = if oficial_path.is_file() {
            cargar_oficial(&oficial_path)?
        } else {
            Vec::new()
        };

        let queries_enapres = cargar_lineas_opcional(&dir.join("queries/query_pack.txt"))?;
        let queries_inseguridad = cargar_lineas_opcional(&dir.join("queries/inseguridad.txt"))?;
        let queries_servicios = cargar_lineas_opcional(&dir.join("queries/servicios.txt"))?;

        Ok(Self {
            taxonomia,
            taxonomia_inseguridad,
            taxonomia_servicios,
            feeds,
            medios,
            oficial,
            queries_enapres,
            queries_inseguridad,
            queries_servicios,
        })
    }
}

pub fn cargar_taxonomia_enapres(path: &Path) -> Result<TaxonomiaEnapres, String> {
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .from_path(path)
        .map_err(|e| format!("Error abriendo {}: {e}", path.display()))?;
    let mut out = TaxonomiaEnapres::default();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| format!("Error CSV {}: {e}", path.display()))?;
        let nivel = rec.get(0).unwrap_or("").trim().to_ascii_lowercase();
        let categoria = rec.get(1).unwrap_or("").trim().to_string();
        let termino = norm_es(rec.get(2).unwrap_or("").trim());
        if termino.is_empty() {
            continue;
        }
        match nivel.as_str() {
            "ancla" => out.anclas.push(termino),
            "exclusion" => out.exclusiones.push(termino),
            _ => out.temas.push((termino, categoria)),
        }
    }
    Ok(out)
}

pub fn cargar_taxonomia_area(path: &Path) -> Result<TaxonomiaArea, String> {
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .from_path(path)
        .map_err(|e| format!("Error abriendo {}: {e}", path.display()))?;
    let mut out = TaxonomiaArea::default();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| format!("Error CSV {}: {e}", path.display()))?;
        let nivel = rec.get(0).unwrap_or("").trim().to_ascii_lowercase();
        let categoria = rec.get(1).unwrap_or("").trim().to_string();
        let termino = norm_es(rec.get(2).unwrap_or("").trim());
        if termino.is_empty() {
            continue;
        }
        match nivel.as_str() {
            "ancla" => out.anclas.push((termino, categoria)),
            "exclusion" => out.exclusiones.push(termino),
            _ => out.temas.push((termino, categoria)),
        }
    }
    Ok(out)
}

pub fn cargar_feeds(path: &Path) -> Result<Vec<FeedFuente>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Error leyendo {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((nombre, url)) = l.split_once('|') {
            let nombre = nombre.trim().to_string();
            let url = url.trim().to_string();
            if !nombre.is_empty() && !url.is_empty() {
                out.push(FeedFuente { nombre, url });
            }
        }
    }
    Ok(out)
}

pub fn cargar_medios(path: &Path) -> Result<MediosConfig, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Error leyendo {}: {e}", path.display()))?;
    let mut cfg = MediosConfig::default();
    let mut seccion = "prensa";
    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.eq_ignore_ascii_case("[prensa]") {
            seccion = "prensa";
            continue;
        }
        if l.eq_ignore_ascii_case("[redes]") {
            seccion = "redes";
            continue;
        }
        let parts: Vec<&str> = l.split('|').collect();
        if parts.len() >= 2 {
            let entry = MedioWatchlist {
                dominio: parts[0].trim().to_string(),
                nombre: parts[1].trim().to_string(),
                nota: parts.get(2).copied().unwrap_or("").trim().to_string(),
            };
            if !entry.dominio.is_empty() {
                if seccion == "redes" {
                    cfg.redes.push(entry);
                } else {
                    cfg.prensa.push(entry);
                }
            }
        }
    }
    Ok(cfg)
}

pub fn cargar_oficial(path: &Path) -> Result<Vec<NotaOficial>, String> {
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .from_path(path)
        .map_err(|e| format!("Error abriendo {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| format!("Error CSV {}: {e}", path.display()))?;
        let titulo = rec.get(2).unwrap_or("").trim().to_string();
        let url = rec.get(4).unwrap_or("").trim().to_string();
        if titulo.is_empty() && url.is_empty() {
            continue;
        }
        let temas = rec
            .get(7)
            .unwrap_or("")
            .split([';', ','])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        out.push(NotaOficial {
            fecha_pub: rec.get(0).unwrap_or("").trim().to_string(),
            fuente: rec.get(1).unwrap_or("").trim().to_string(),
            titulo,
            snippet: rec.get(3).unwrap_or("").trim().to_string(),
            url,
            query: rec.get(5).unwrap_or("").trim().to_string(),
            score: rec.get(6).unwrap_or("10").trim().parse().unwrap_or(10),
            temas,
            alerta_ruido: rec.get(8).unwrap_or("").trim().to_string(),
        });
    }
    Ok(out)
}

fn cargar_lineas_opcional(path: &Path) -> Result<Vec<String>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Error leyendo {}: {e}", path.display()))?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(ToString::to_string)
        .collect())
}
