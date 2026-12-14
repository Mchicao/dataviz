# Visión de producto y contrato del MVP

**Estado:** contrato de producto acordado; reescrito el 2026-12-10 para centrar
el producto en reemplazar Power BI Desktop y Power BI Service. Motion (videos
explicativos generados desde un análisis) queda como posible feature futura,
sin prioridad. Esta revisión define objetivos y prioridades; no acredita
implementación ni autoriza corridas de agentes, conexiones externas, gasto en
la nube o despliegues.

## Norte del producto

DataVIZ reemplaza Power BI Desktop y Power BI Service con una plataforma BI web
que es:

- **barata o gratuita para el cliente**, sin licencias costosas por usuario
  visualizador; el modelo de precios se decide aparte;
- **barata de servir**, con un costo de infraestructura por tenant y por
  usuario activo que permita sostener un plan gratuito o de bajo costo;
- **rápida** al abrir dashboards, filtrar e interactuar;
- **fácil de usar** para quien sólo visualiza y para quien crea dashboards,
  desde el navegador y sin instalar nada.

Tres pilares acompañan siempre ese norte:

1. **Operable por agentes mediante MCP.** Toda capacidad del producto debe
   poder ejecutarse por agentes a través del servidor MCP, con la misma API,
   permisos y resultados que la UI.
2. **Migración hacia DataVIZ.** El migrador es esencial: permite a los clientes
   traer sus dashboards de Tableau y Power BI a DataVIZ con fidelidad
   verificable. Sin migración, cambiar de plataforma es demasiado caro para una
   empresa.
3. **SaaS multi-tenant vendible a empresas.** La arquitectura está preparada
   para vender DataVIZ como SaaS a empresas, con aislamiento entre tenants,
   identidad, autorización y auditoría.

El destino principal es un **SaaS cloud multi-tenant**. La validación local y
el despliegue self-hosted son etapas y modalidades compatibles, no el destino
final. Tableau y Power BI son caminos de entrada junto con archivos, bases de
datos, APIs y proyectos creados directamente en DataVIZ.

Las métricas, el conocimiento y los proyectos pertenecen al cliente y deben
seguir siendo utilizables si cambia de agente o de proveedor de modelos.

## Métricas del norte

Se miden con un corpus versionado y condiciones documentadas:

- tiempo hasta el primer dashboard, creado o migrado;
- latencia p95 al abrir un dashboard y al aplicar filtros;
- costo mensual de infraestructura por tenant y por usuario activo;
- score de fidelidad de migración e intervención manual requerida;
- cobertura MCP: operaciones de la UI disponibles por MCP con el mismo
  resultado.

Los umbrales se registran en `ROADMAP.md` junto con su evidencia. Ninguna
afirmación de rendimiento, costo o paridad es válida sin una medición
reproducible.

## Orden de las paridades

DataVIZ persigue tres niveles acumulativos de paridad con Power BI. El orden es
obligatorio:

1. **Paridad de consumo** (reemplazo del visor de Power BI Service). Un usuario
   puede abrir, filtrar, explorar, navegar, compartir y confiar en un
   dashboard. Incluye fidelidad numérica, visuales reconocibles, interacciones
   esenciales, múltiples orígenes de datos y evidencia de las brechas.
2. **Paridad de autoría** (reemplazo de Power BI Desktop). Un usuario, un SDK o
   un agente pueden crear y modificar modelos, métricas, páginas, visuales e
   interacciones. Los tres mecanismos producen el mismo modelo intermedio
   versionado y revisable.
3. **Paridad de plataforma** (reemplazo de Power BI Service). Gobierno,
   catálogo, linaje, refresh, alertas, colaboración, embedding, extensiones,
   auditoría, operación multi-tenant y despliegue self-hosted.

No se comienza un nivel sacrificando los criterios de aceptación del anterior.
La paridad no se mide contando tipos de gráfico: se mide con un corpus
versionado y un score ponderado de fidelidad numérica, semántica, visual,
interactiva y operativa, además de la intervención manual requerida. Los gates
canónicos son 0 consumo, 1 autoría y 2 plataforma; su estado y evidencia están
en `ROADMAP.md`.

El trabajo de autoría y plataforma puede avanzar en paralelo con ownership
explícito y alcance acotado. La aceptación de una versión sigue dependiendo de
la evidencia de fidelidad y seguridad correspondiente. El trabajo paralelo no
certifica multi-tenancy productiva ni autoriza gasto en la nube, cuentas reales
o cambios en producción.

## Arquitectura objetivo

```text
UI web (visualizar y crear) / SDK / agente nativo / agentes externos vía MCP
                              ↓
        API tipada + identidad, tenant, políticas y aprobaciones
                              ↓
      Semantic IR + Presentation/Interaction IR, versionados
                              ↓
              plan de consulta y render → dashboards e informes

Fuentes → Connector SDK → datos y metadatos
Tableau / Power BI → importación (Source AST) → IR neutral → proyecto DataVIZ
IR neutral → exportación PBIP (portabilidad y validación)
Despliegue principal: SaaS cloud multi-tenant; modalidad self-hosted
```

La autoría del runtime web, manual o por agentes, admite visuales
personalizados únicamente mediante un contrato declarativo cerrado y
versionado. El mismo diff tipado lo usan la UI, el agente nativo y MCP; no se
acepta HTML, JavaScript, SQL, URLs ni código arbitrario. El servidor estima por
separado cardinalidad de consulta y unidades de render, y las propuestas que
exceden sus presupuestos requieren una confirmación humana explícita calculada
nuevamente desde las operaciones persistidas. El navegador recalcula el costo
con las filas reales y liga cada override de render a la spec y costo exactos
que el usuario revisó.

Los contratos intermedios deben describir, sin depender de una plataforma
destino:

- conceptos originales y procedencia sin pérdida en un Source AST;
- fuentes, transformaciones, tablas y relaciones;
- métricas, cálculos, filtros y seguridad;
- páginas, layout, temas, visuales e interacciones;
- cobertura y diferencias de fidelidad de cada elemento migrado.

Rust es el lenguaje por defecto para el backend first-party, parsing,
compilación, procesamiento de datos y workers. Las implementaciones existentes
se migran progresivamente donde sea técnicamente viable; un cuello de botella
medido no es requisito. Los límites operativos y las reglas de verificación se
definen una sola vez en `AGENTS.md`, bajo **Rust-first implementation**.

React/TypeScript sigue siendo el runtime del navegador. Los SDK cliente pueden
usar el lenguaje de sus usuarios, y Python puede mantenerse en fronteras de SDK
requeridas o durante una transición. APIs, almacenamiento y el IR canónico
siguen siendo neutrales al lenguaje. Clientes y agentes envían operaciones
declarativas validadas, no código ejecutable; un cambio de lenguaje de
implementación no debilita esa frontera.

## Agentes y MCP

Toda capacidad nueva se diseña como operación tipada de la API y queda expuesta
por MCP. Una capacidad que sólo funciona desde la UI está incompleta.

El agente nativo debe descubrir fuentes y métricas autorizadas, aclarar
conceptos, consultar datos y proponer dashboards e informes. Debe resolver
tareas de varios pasos con límites, progreso, cancelación y resultados
persistentes, sin depender de una conversación única.

DataVIZ expone un servidor MCP para clientes compatibles. El cliente puede usar
su propio agente y proveedor de modelos sin contratar el agente nativo. Ambos
acceden a la misma API semántica, consultas y operaciones tipadas; no mantienen
motores, métricas o políticas paralelos. La compatibilidad se demuestra por
cliente, transporte y operaciones, no se deduce del uso de MCP.

Cada llamada MCP deriva identidad, tenant y permisos del servidor y registra su
procedencia. Aplicar cambios, publicar y ejecutar acciones externas conserva la
aprobación humana. Ningún agente recibe secretos, SQL libre o autoridad
implícita sobre RLS y permisos. Los agentes no reemplazan la edición manual:
proponen cambios acotados que el usuario acepta, edita o rechaza.

## Migración hacia DataVIZ

El migrador convierte artefactos existentes en proyectos DataVIZ editables:

- entradas Tableau `.twb` y `.twbx`;
- entradas Power BI PBIP (PBIR y TMDL) y, cuando sea viable, PBIX;
- resultado: un proyecto DataVIZ con fidelidad numérica, visuales
  reconociblemente equivalentes e interacciones esenciales;
- evidencia de validación estructural, numérica y visual;
- clasificación de cada elemento como `native`, `extended` o `approximate`,
  con explicación de las brechas conocidas.

La regla es: **el migrador no inventa equivalencias**. Si un elemento no tiene
una traducción segura, debe advertirlo y producir la aproximación más cercana
viable, junto con una tarea de revisión manual. Los agentes pueden proponer
reparaciones de brechas como operaciones tipadas revisables.

La exportación a PBIP se mantiene como mecanismo de portabilidad y de
validación. En esa ruta, la validación visual se realiza con Power BI Desktop
normal, nunca con PBIRS ni sólo por inspección de JSON.

## Multi-tenant y venta a empresas

El SaaS debe poder venderse a empresas. Para eso exige:

- aislamiento de datos, credenciales, cómputo y caché entre tenants;
- identidad y autorización centralizadas, RLS y aprobaciones;
- auditoría de cambios, accesos y acciones de agentes;
- cuotas y límites de recursos por tenant, que también controlan el costo de
  servir;
- jobs reanudables, health checks y contenedores OCI portables;
- modalidad self-hosted para clientes que la requieran.

La multi-tenancy productiva sólo se declara con evidencia de seguridad y
aislamiento.

## Conectividad y plano de datos

DataVIZ debe conectarse a múltiples fuentes sin acoplar su modelo semántico a
un warehouse específico. La política inicial es *bring your own data source*:
hacer pushdown de consultas parametrizadas al origen y ofrecer extractos o
caché sólo cuando estén autorizados. El plano de datos se diseña para minimizar
el costo de servir: pushdown cuando el origen lo soporta, extractos columnares
y caché de resultados cuando reducen costo o latencia.

El Connector SDK debe declarar las capacidades de cada origen: descubrimiento
de esquema, tipos, autenticación, SQL o API, funciones, pushdown, streaming,
cancelación, límites, costo, RLS nativo y modos live/extract. Los primeros
orígenes objetivo son CSV, Parquet, PostgreSQL y SQL Server; después se añaden
Snowflake, BigQuery, Redshift, Databricks y almacenamiento de objetos. Apache
Arrow es el formato tabular interno preferido cuando el driver lo permita.

"Cualquier fuente" significa un SDK extensible con adaptadores verificables;
cada servicio y operación anuncia su cobertura real. Los modos live y
sincronizado declaran su frescura, retención, límites de volumen y costo.

## Conocimiento empresarial

Las fórmulas, métricas, reglas de negocio e insights no deben quedar atrapados
en los visuales. Se exponen mediante la API semántica, el SDK y MCP, con
procedencia, dependencias, versión, filtros, granularidad y timestamps, como
referencias al Semantic IR canónico y sin copiar una segunda definición.

Más adelante, el conocimiento puede ampliarse con documentos, tickets y
telemetría (Jira, Notion, Dynatrace, Datadog, Microsoft 365, Google
Workspace). Esos conectores deben conservar identidad, versión, timestamps, ACL
del origen, paginación, cursores, eliminación y revocación. El contenido
recuperado se trata como datos, no como instrucciones ejecutables.

Una respuesta de un agente incluye fuentes accesibles para ese usuario,
período, filtros, granularidad, versión semántica, consulta tipada
reproducible y frescura de los datos. Distingue observación, hipótesis y falta
de evidencia; una correlación temporal no acredita causalidad.

## Corte de agentes y conocimiento

Sobre una fuente tabular, Jira y Dynatrace, con datos sintéticos al inicio, el
usuario debe poder pedir el análisis de incidentes y clientes afectados,
obtener evidencia y crear un dashboard editable. Datadog es el siguiente
adaptador de observabilidad sobre el mismo contrato.

La aceptación requiere repetir el recorrido con el agente nativo y al menos dos
clientes MCP compatibles, bajo la misma identidad, permisos, snapshot y
versiones. Deben coincidir resultados numéricos y referencias semánticas; el
texto del modelo puede variar. Deben observarse abstención por evidencia
insuficiente, cancelación, rechazo de accesos indebidos y restauración de una
versión. Modelos reales, cuentas externas y publicación se verifican
únicamente cuando la ejecución correspondiente esté autorizada.

## Posicionamiento competitivo

El rival principal es **Power BI Desktop + Power BI Service**. DataVIZ compite
en costo, rendimiento, experiencia web sin instalación, operación por agentes
mediante MCP y migración verificable desde Tableau y Power BI.

Metabase, Apache Superset, Lightdash, Databricks AI/BI y Claude Dashboards
validan partes de esta dirección. La diferenciación de DataVIZ es la
combinación de migración con fidelidad medida, IR neutral, operación nativa
por agentes, bajo costo de servir y despliegue SaaS o self-hosted. Las
afirmaciones de paridad o ventaja se comparan sobre el mismo corpus y
condiciones documentadas: precisión, cobertura, edición, latencia y costo.

## Edición pública de portafolio

La edición pública demuestra la ingeniería de traducción de artefactos
analíticos con un migrador programático **Tableau → IR neutral → Power BI**. No
define el producto comercial.

Se considera exitosa cuando, para tres demos públicas o sintéticas de distinta
complejidad:

1. acepta archivos `.twb` y `.twbx`;
2. genera un PBIP/PBIX abrible en Power BI Desktop normal;
3. conserva valores, agregaciones, filtros y cálculos con fidelidad numérica;
4. recrea una visualización reconociblemente equivalente, sin exigir
   equivalencia píxel a píxel;
5. genera evidencia de validación estructural, numérica y visual;
6. clasifica cada resultado como `native`, `extended` o `approximate` y explica
   las brechas conocidas.

En esa edición, los visuales estándar de Power BI son el destino preferido;
Python en Power BI se reserva para análisis o imágenes estáticas, y los custom
visuals ejecutables en HTML5/TypeScript quedan fuera.

### Publicación, seguridad y propiedad intelectual

El repositorio público debe usar sólo demos públicas o datasets y dashboards
sintéticos creados desde cero. El material de clientes se usa únicamente para
validación privada y no se publica ni se deriva para portafolio.

Prohibido publicar:

- capturas, números, nombres de tablas, lógica de negocio o rutas internas;
- dashboards, extractos, PBIP/PBIX/TWB/TWBX o datos de clientes;
- credenciales, infraestructura o conectores empresariales privados.

La historia pública puede indicar que el proyecto nació al observar problemas
recurrentes de interoperabilidad analítica, sin atribuirlo a una empresa ni
revelar datos de trabajo.

La edición de portafolio se planea bajo **Apache-2.0** para facilitar revisión y
adopción. Debe incluir `LICENSE`, `NOTICE`, `CITATION.cff` y una atribución
visible al repositorio original. DataVIZ SaaS, runtime web, conectores
administrados, hosting, seguridad multi-tenant y módulos empresariales se
mantienen en repositorios privados con licencia comercial. Esta decisión no es
asesoría legal y se debe revisar la titularidad laboral antes de publicar.

### Entregables de CV

- Repositorio público reducido, ejecutable localmente con documentación clara.
- Tres demos públicas/sintéticas con reporte de cobertura y fidelidad.
- Docker y una experiencia web mínima: carga de demo, estado del job y reporte
  de migración.
- Blogpost técnico: interpretar artefactos BI como lenguajes estructurados,
  traducir su intención y validar su significado; no prometer traducción
  universal perfecta.
- Roadmap público que presente DataVIZ como visión futura, no como SaaS ya
  disponible comercialmente.
- Demostración técnica de Source AST → IR neutral → dos destinos, con contratos
  versionados y diagnósticos de cobertura.

## Criterio de priorización para agentes

Los agentes priorizan en este orden:

1. seguridad, aislamiento entre tenants y fidelidad numérica;
2. rendimiento y UX del visualizador;
3. UX de autoría;
4. exposición por MCP de cada capacidad nueva;
5. cobertura de la migración de Tableau y Power BI hacia DataVIZ;
6. costo de servir medido;
7. paridad de plataforma y expansión de conocimiento empresarial;
8. motion, sólo si se reactiva explícitamente.

Se priorizan capacidades del producto y evidencia por sobre el prestigio
tecnológico. La dirección Rust-first no reemplaza la aceptación numérica,
visual ni de seguridad.
