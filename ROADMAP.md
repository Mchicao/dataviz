# Roadmap de DataVIZ

Fuente única de estado, prioridades y evidencia. El qué y el porqué del
producto viven en `Docs/architecture/PRODUCT_VISION_AND_MVP_CONTRACT.md`; este
roadmap le está subordinado. Los planes, sprints, handoffs y reportes
anteriores fueron eliminados el 2026-12-10 y siguen disponibles en el historial
de git.

**Última actualización:** 2027-01-01.

## Reglas vigentes

- Orden de aceptación: consumo → autoría → plataforma. Un gate cerrado sólo se
  reabre ante una regresión evidenciada.
- UI, SDK y agentes producen el mismo IR y el mismo diff versionado. Toda
  capacidad nueva queda expuesta por MCP.
- Los agentes no reciben secretos, SQL libre, cambios de RLS ni autoridad de
  publicación. Toda publicación exige aprobación humana registrada.
- Los permisos de consumir, crear/modificar, solicitar publicación, publicar,
  revertir y administrar conexiones son separables. El autor propone RLS, el
  administrador de workspace la revisa y el administrador de tenant puede
  imponer o bloquear políticas globales.
- Si falta un visual, el agente puede proponer un equivalente web declarativo o
  preguntar al usuario; siempre como propuesta versionada con aprobación.
- Rendimiento y costo sólo se afirman con benchmarks reproducibles: latencia,
  volumen, concurrencia, costo, caché, streaming y cancelación.
- Corpus y evidencia publicable usan exclusivamente demos públicas o sintéticas.
- El destino es `Mchicao/dataviz`, público. Los cambios revisados se publican
  ahí sin historial privado, material de clientes ni trabajo ajeno sin
  commitear.
- No hay autorización para infraestructura pagada nueva, datos reales de
  clientes, migraciones destructivas ni para saltar controles de seguridad de
  dependencias.

## Métricas del norte

| Métrica | Umbral | Estado |
| --- | --- | --- |
| Latencia p95 input → paint, interacción cálida del visor | ≤ 200 ms en navegador real | Local Chrome 158 (`measure-viewer-p95.mjs`, 10.000 filas, 3 warmup + 12 muestras): filtro 21,9/29,2 ms, página 15,6/16,7 ms, zoom 13,6/14,8 ms (`95ff2595`). Sin medición hosted. |
| Costo mensual por tenant y por usuario activo | Por definir | Sin medición en dólares. RSS al arrancar (Windows, mediana de 7): API 190→120 MiB, worker 189→86 MiB (2026-12-11). Worker en reposo: ~0,17 sentencias SQL/s por tenant (antes ~2 con sondeo cada 5 s). |
| Tiempo hasta el primer dashboard (creado o migrado) | Por definir | Sin medición. |
| Fidelidad de migración | Score ponderado del corpus | Gate 0 cerrado para el corpus declarado. |
| Cobertura MCP de operaciones de UI | 100 % de capacidades nuevas | `rust/dataviz-mcp/tests/integration/coverage.rs` clasifica las 94 operaciones API: 76 tienen herramienta entre las 38 de negocio y 18 están excluidas con motivo (secretos, aprobación o escritura humana, enlaces de invitación, descargas y variantes ya cubiertas por otra ruta). No queda ninguna sin clasificar. La prueba verifica el catálogo y las rutas registradas, no la paridad de cada resultado con la UI. |

Cada medición registra carga de trabajo, hardware, warmup y repeticiones.
CPU/consulta, servidor, carga en frío y red se reportan por separado; un spinner
o un timing de jsdom no prueban el presupuesto de interacción.

## Estado por gate

### Gate 0 — consumo: CERRADO (2026-08-31)

Cierre fail-closed: 8/8 casos pasan todas las dimensiones, 51/51 consultas DAX
frescas coinciden, 8/8 `design_equivalence`, 28/28 capturas sin errores,
overflow ni reducción de marcas, y 56/56 referencias de evidencia verifican
SHA-256. Cubre estructura, números, runtime real, fidelidad visual,
navegación/interacciones, regresión e integridad de artefactos.

Pendientes menores que no reabren el gate:

- [x] Indicadores o controles cuando hay más páginas que ancho disponible.
- [ ] Autenticación operativa de Azure Maps, sin tocar credenciales.
- [x] Zoom de gráficos canónicos en viewports pequeños.

### Gate 1 — autoría: ACTIVO

- [x] Operaciones tipadas que crean y modifican Semantic, Presentation e
  Interaction IR (`rust/semantic-authoring`).
- [x] Canvas web editable sobre los contratos canónicos: typed ops, diff,
  versión, rollback y continuidad al visor.
- [x] Cambios de agentes como propuestas versionadas: preview → aprobación
  humana → draft con RLS → rollback (E2E 2026-10-09).
- [x] Diff, undo y validación antes de publicar; aprobación humana versionada.
- [x] Cerrar el recorrido revisión → aprobación → activación de publicación en
  la UI, conservando la validación atómica de identidad inmutable.
- [x] Visuales declarativos extensibles (Custom Visual Grammar v2): contrato
  cerrado en Rust y TypeScript (`bar`, `line`, `area`, `point`, `text`,
  `rect`, `rule` y `arc` polar), catálogo unificado de visuales nativas y custom
  (`search_visual_capabilities`), renderizador web SVG
  v2 (cartesiano y polar) y editor diferido de capas (`CustomVisualEditor.tsx`).
- [~] Brechas de autoría restantes y autoría móvil completa (drawer móvil
  `<=900 px`, controles táctiles, 126/126 pruebas y Chrome headless 375×812–
  1440×900 verificados; faltan flujos de autoría restantes de punta a punta).

### Gate 2 — plataforma: PARCIAL

- [x] Jobs reanudables, refresh programado y observabilidad. Hecho: refresh
  durable con leases, recuperación tras reinicio, reintentos, programación
  (60–604.800 s, zona horaria, política de intervalos perdidos, 1–5 intentos,
  cancelación, historial de 20 corridas), almacén cifrado de credenciales con
  bindings durables y fencing ante reinicio (`0026`, verificado en PostgreSQL
  16.15), `/metrics`, `/health`, despacho por la cola de jobs
  (`rust/service-migration`) y extracción real PostgreSQL sobre `sslmode=verify-full`
  TLS generando snapshot Parquet inmutable + borrador sin autopublicación
  (`b1aaa35b`, con rechazo fail-closed de schema drift y límite de filas).
- [x] Catálogo persistente de workspaces y proyectos con invitaciones,
  membresía, sharing y revocación inmediata (verificado en PostgreSQL 16.15:
  20/20 catálogo + 7/7 rutas HTTP sobre adaptador PG real demostrando consumo
  del reporte aprobado por segundo usuario, revocación inmediata y aislamiento
  de tenant ajeno).
- [ ] Login y onboarding con el IdP existente (Logto). Tokens fuera del
  almacenamiento persistente del navegador; issuer, audience y tenant validados
  en el servidor.
- [ ] **Compatibilidad de dashboards guardados, obligatoria antes de incorporar
  al primer cliente.** Durante el desarrollo se permiten cambios incompatibles.
  Fijar la primera versión soportada de los formatos de modelo semántico,
  presentación e interacciones, independientes de la versión de la aplicación.
  - [ ] Encadenar migraciones automáticas desde cada formato soportado.
    Validar el resultado en una nueva versión y conservar el original
    recuperable. Simular un fallo y comprobar que se registra, que el dashboard
    publicado permanece intacto y que se puede reintentar sin duplicar cambios.
  - [ ] Mantener un corpus versionado de dashboards públicos o sintéticos
    guardados con cada versión soportada. Antes del primer cliente, ensayar
    una actualización completa y la recuperación del original.
  - [ ] Antes de cada lanzamiento, ejecutar el corpus en CI con datos fijos.
    Verificar apertura, edición, guardado y reapertura sin pérdidas, resultados
    numéricos, equivalencia visual, filtros, interacciones, permisos, RLS y
    presupuestos de rendimiento. Bloquear el lanzamiento ante regresiones y
    exigir revisión explícita de los cambios intencionales de comportamiento.
- [x] Aislamiento multi-tenant, restauración de backups, concurrencia acotada y
  una fuente real soportada, demostrados sobre PostgreSQL 16.15 real:
  aislamiento con rol `NOBYPASSRLS` (`5cd7b846`, `b1aaa35b`), drill de
  `pg_dump`/`pg_restore` con paridad 100 % de filas/digests y 0 fugas
  (`1605198e`, `scripts/deploy/pg_backup_restore_drill.py`), concurrencia
  acotada de leases y CAS sin pérdida de escrituras (`b1aaa35b`) y fuente
  PostgreSQL real sobre `sslmode=verify-full` TLS (`b1aaa35b`).
- [~] Catálogo, linaje, gobierno, colaboración (marcadores compartidos por
  tenant en `0024`), embedding y alertas. Linaje, alertas, suscripciones y
  tokens de embedding están pendientes: su prototipo en memoria, nunca conectado
  al servicio, se retiró del código.
- [~] Billing y entitlements, entregas y accesibilidad (WCAG 2.1 AA teclado,
  contención y restauración de foco, Escape, `aria-live` y anillos visibles
  verificados con 814/814 pruebas Vitest y Chrome headless 1440×900/375×812;
  faltan billing, entitlements y entregas).
- [~] API semántica, SDK y MCP con operaciones tipadas, RLS y auditoría. MCP
  HTTP validado con clientes reales (OpenCode/GLM 7/7, AGY/Gemini 7/7),
  herramientas de validación, preview, propuestas, análisis avanzado y
  marcadores en Rust, descubrimiento progresivo de visuales
  (`search_visual_capabilities`) y RAG gobernado de conocimiento empresarial v1
  (`rust/knowledge-rag` con chunking determinista y BM25, migraciones `0025` y
  `0026` verificadas en PostgreSQL 16.15, panel diferido `Conocimiento` en
  Studio con citas resaltadas en `7c5248d2`, benchmark sintético de 10.000
  chunks en `1605198e` con Recall@10 = 1,0, MRR = 1,0, 0 fugas ACL/tenant y
  Rust `--serve` p50/p95 31,57/38,31 ms — 2,74× sobre Python; embeddings densos
  quedan para Fase 2).
- [~] Self-hosted: `deploy/g2a` levanta db, migraciones, MinIO, API, worker,
  `mcp` en Rust (`dataviz-mcp --http`, non-root `read_only: true`, `cap_drop: [ALL]`),
  web (`nginx-unprivileged` non-root en `:8080`, `cap_drop: [ALL]`,
  `read_only: true`) y Logto (con healthcheck dedicado, bootstrap automatizado
  `scripts/deploy/g2a_bootstrap_logto.py` y `/mcp` en Nginx apuntando al
  servidor Rust), y ejecuta un `TABLEAU_IMPORT` completo. Falta el corpus
  completo y validar contenedores activos con Docker daemon encendido.

## Prioridades activas

Orden del contrato: seguridad y fidelidad → rendimiento y UX del visor → UX de
autoría → MCP → migración → costo de servir → plataforma.

1. **Migración hacia DataVIZ.** Validar las rutas reales de importación Power BI
   y Tableau sobre artefactos sintéticos o públicos con oráculos numéricos
   independientes, y publicar la vitrina en
   `https://demo.matiaschicao.cl/migration` con las vistas ilustrativas y las
   funciones no soportadas etiquetadas. Un mock visual no es evidencia del
   importador. La hidratación Power BI decodifica Vertipaq de PBIX en un
   worker aislado; todavía no ejecuta M.
2. **Rendimiento.** Checks de regresión ejecutables implementados para backend
   (medición histórica de `a8fae732` frente al Python retirado: query_compiler
   0,58/0,65 ms 42,2×, semantic_authoring 0,97/1,11 ms 21,8×, render_plan
   1,15/1,33 ms 17,6×, query_runtime 7,83/8,63 ms 3,6×) y visor en Chrome real
   (`apps/dataviz_web/scripts/measure-viewer-p95.mjs`, `95ff2595`: 10.000 filas
   ≤ 29,2 ms p95 frente a ≤ 200 ms). Falta medición hosted.
3. **Costo de servir.** Medir costo por tenant; reducir trabajo de bundle y de
   consulta en rutas críticas medidas. Cachés acotadas, autorización antes de
   leer caché y resultados ligados a tenant, versión/snapshot inmutable,
   consulta/filtro e identidad RLS resuelta.
   - [x] Imports pesados diferidos; worker despertado por LISTEN/NOTIFY
     (migración 0023) con barrido de respaldo cada 60 s.
   - [x] Assets del Studio con hash, gzip y caché inmutable en Nginx.
   - [x] Por apertura de dashboard: IR validado una vez, consultas idénticas
     ejecutadas una vez, y páginas bajo demanda ligadas a un token de
     materialización.
   - [~] Medir RSS bajo carga y costo hosted; límites de memoria por contenedor
     (carga local medida en `output/validation/perf/load_d6e007b9.json`:
     614–673 MiB RSS, 0 errores; `mem_limit` y `pids_limit` configurables
     añadidos en `deploy/g2a/compose.yaml`, `deploy/compose/compose.yaml` y
     `deploy/compose/compose.local.yaml`, más `no-new-privileges:true` en
     `minio-init`, cubiertos por `tests/operations/test_compose_hardening.py`;
     faltan costo hosted, `cap_drop` verificado en `web` y validación con
     contenedores activos).
   - [ ] Evaluar R2 como endpoint S3 hosted para retirar MinIO.
4. **Storage de datasets (ADR-0003).** Sustituir `serialized_datasets` (copia
   física por versión, JSON 12–17× sobre columnar) por snapshots Parquet
   inmutables y content-addressed por tenant, ejecución DuckDB acotada y
   PostgreSQL como plano de control:
   - [x] manifiestos tipados y round trips de tipos nativos;
   - [x] datasets externalizados a objetos Parquet/Zstandard por tenant (con
     fallback JSON heredado aún activo);
   - [~] DuckDB detrás de la API tipada, con paridad numérica/RLS y límites de
     resultado (medición local hecha; faltan presupuestos p95 hosted en frío y
     en caliente);
   - [x] backfill verificado y controles de ciclo de vida (GC con lease
     implementado, desactivado por defecto).
5. **Plataforma vendible.** Los ítems abiertos de Gate 2, en el orden de la
   lista anterior.

## Backend en Rust: TERMINADO (2026-12-22)

- API, worker, MCP, importadores, compiladores, exportador PBIP, validadores y
  demos corren en Rust. El servicio Python, `core/` y sus imágenes se
  eliminaron; siguen en el historial de git.
- Los resultados del Python retirado quedaron grabados como casos de prueba en
  `rust/*/tests/replay.jsonl` y se comparan por valor en cada corrida.
- Queda Python sólo para generadores de datos de demo, scripts de despliegue y
  el puente ADOMD con Power BI Desktop.
- [x] El directorio administrado de fuentes PostgreSQL se monta con
  `DATAVIZ_POSTGRES_SOURCES_FILE` y `DATAVIZ_POSTGRES_SOURCES_SECRETS_DIR`.
  Importación y refresh programado probados con TLS verificado.

## Bloqueos y riesgos conocidos

- Los 4 fallos live previos en `scripts/utils/test_clusters.ps1` quedaron
  corregidos y verificados en vivo sobre PostgreSQL 16.15 el 2026-12-15
  (`5cd7b846`: 73/73 en verde — MCP 3/3, Snapshot/rollback 8/8, DuckDB live PG
  6/6, Workspace catalog 20/20 + rutas HTTP PG 7/7, RAG 5/5 y plataforma 24/24).
- Presupuestos de bundle en verde localmente (8/8 pasan al 2026-12-15 sin subir
  umbrales; `dataviz-web.umd.js` en 204,41/66,18 KiB frente a 224/69 KiB,
  `Studio local viewer` en 369,00/121,86 KiB frente a 380/125 KiB y
  `SaaS viewer` en 368,10/119,96 KiB frente a 380/125 KiB tras separar hojas de
  estilo de visuales opcionales en `95ff2595`; `814/814` pruebas Vitest). El
  workflow `DataVIZ Web` sigue deshabilitado manualmente en CI.
- `npm audit` en `apps/dataviz_web` en 0 vulnerabilidades (2026-12-14, tras
  subir `wrangler` a `4.173.1` respetando `min-release-age=3`).
- `Mchicao/dataviz` fue promovido selectivamente y publicado en público el
  2026-12-14 (`405a464`) sin historial privado ni material de clientes; mantener
  revisiones selectivas en promociones futuras.
- `DATAVIZ_CONNECTOR_CREDENTIALS_KEY` debe provisionarse en el despliegue.
- Pendiente revisión humana de licencia GPL de FFmpeg si se retoma motion.

## Futuro condicionado

Se activa sólo cuando se cumple su condición de entrada. No es trabajo
inmediato.

- **Self-hosted productivo.** Cuando un cliente real lo necesite: consolidar y
  probar los assets existentes de compose, backup y restore; contenedores
  non-root y secretos montados. Sin Kubernetes, Helm, Postgres HA, workers
  distribuidos ni multi-región hasta que una medición lo exija.
- **Worker híbrido.** Cuando un cliente requiera fuentes inaccesibles desde la
  nube, credenciales dentro de su red o política sólo-saliente: registro
  mínimo, gramática cerrada de trabajos, long polling, mapeo local de
  credenciales e idempotencia.
- **Cloud administrada y escala.** Instrumentar antes de autoescalar y escalar
  sólo el cuello de botella medido. Economía del visor: el costo de refresh
  escala con el trabajo de datos; el costo del visor, con entrega HTTP/objetos
  barata. Las cargas de gráficos usan datos en caché o extraídos antes que el
  warehouse del cliente.
- **Semántica compartida y datamarts.** Detectar métricas y dimensiones
  duplicadas entre dashboards con niveles de equivalencia (`proven`,
  `candidate`), proponer datamarts con grano inferido y ejecutarlos sólo tras
  benchmark, paridad, aprobación, canary y rollback por puntero de versión.
- **Conocimiento empresarial.** Conectores Jira, Notion, Dynatrace, Datadog,
  Microsoft 365 y Google Workspace, según el contrato.
- **Motion.** Videos explicativos generados desde un análisis. Existe un spike
  validado (render h264 1920×1080, binds sellados al snapshot, captions VTT).
  Posible feature futura, sin prioridad.
- **Backlog sin prioridad:** wizard de conexión, Data Dictionary desde metadatos
  Tableau, Calculation Groups, Direct Lake y conectores Fabric, forecast sobre
  el modelo semántico, copiloto DAX.

Toda integración de modelos usa mecanismos autorizados, cuotas ya disponibles y
contratos explícitos; no se automatizan suscripciones web ni se habilitan
servicios de pago sin autorización.

## Evidencia vigente

- Gate 0: `output/validation/dataviz_g0_final_20260831_v2/evidence_final/g0_evidence_20260830.json`.
- Gate 1, SDK: `output/validation/dataviz_gate1_20260831/p1_author/p1_author_manifest.json`.
- Gate 1, propuestas de agentes: `output/validation/dataviz_open_intelligence/ui_flow_20261009/`.
- Refresh, navegador (55 checks): `output/validation/saas-20261111/refresh-integration/report.json`.
- Refresh, SQL: `output/validation/saas-20261111/refresh-sql/evidence.json`.
- Editor, navegador (50 checks): `output/validation/saas-20261111/editor-integration/report.json`.
- Vitrina de migración: `output/validation/migration_showcase_20261111T053138/manifest.json`.
- Rendimiento de migración: sin herramienta vigente desde que se retiró el
  servidor Python que medía (los artefactos `output/validation/...` anteriores residen en disco local, sin
  seguimiento en git).
