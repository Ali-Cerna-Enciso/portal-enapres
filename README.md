# Radar Web — Colector Automático de Noticias (Rust + GitHub Actions)

Repositorio público mínimo dedicado exclusivamente a la recolección automática de
noticias públicas (Google News, Bing News, GDELT y fuentes RSS) y su empaquetado en
el Release fijo `radar-latest` vía GitHub Actions (4 corridas diarias).

- `crates/enapres-domain`: normalización de texto e inferencia de departamentos.
- `crates/enapres-collector`: colectores RSS/GDELT, clasificación temática y archivado mensual.
- `crates/enapres-pack`: empaquetado `--solo-radar` hacia chunks `.js` comprimidos con gzip.
- `bases/radar_web/monitoreo_cfg/`: taxonomías, fuentes y consultas públicas.
- `.github/workflows/radar_web.yml`: flujo programado que restaura `radar_estado.tar.gz`,
  recolecta noticias nuevas y actualiza los assets del Release `radar-latest`.
