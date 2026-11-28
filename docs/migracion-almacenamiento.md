# Llevar una base de datos a los formatos de almacenamiento actuales

Esta versión guarda los datos en formatos más pequeños y más rápidos (fases
1–13 de [la hoja de ruta de almacenamiento](roadmap/STORAGE_AND_INDEXING_OPTIMIZATION.md)).
Una base escrita por una versión anterior se abre tal cual y sigue
funcionando: nada se reescribe al abrirla, y lo que ya guarda se queda en
el formato en que se escribió. Las escrituras y los índices nuevos usan los
formatos nuevos. Esta guía explica cómo poner al día lo que ya está
guardado, con `grafeno storage`, y cómo volver atrás.

In English: [storage-migration.md](storage-migration.md).

## Qué cambió

| Formato | Qué hace | Se escribe por defecto | Layout de un archivo que lo tiene |
| --- | --- | --- | --- |
| Registros binarios comprimidos | Nodos, aristas, textos y registros comprimidos con un diccionario por namespace; nodos y aristas como registros binarios tipados | Sí, cuando un namespace llega a 1.000 registros (entonces se entrenan los diccionarios) | 20 |
| Postings de texto completo | Los índices de texto completo guardan una entrada por término y nodo | Sí, para los índices construidos o reconstruidos | 21 |
| Enlaces vectoriales por número | Los grafos vectoriales guardan los vecinos como números pequeños | Sí, para los espacios vectoriales creados o compactados | 22 |
| Políticas de indexación | Los namespaces nuevos de un servidor indexan sus propiedades solos | Sí, para los namespaces nuevos de un servidor | (sin layout) |

Una versión lee todos los layouts hasta el suyo y rechaza uno más nuevo. Un
archivo se queda en el layout de la versión más antigua que puede leerlo
hasta que guarda uno de estos formatos; entonces las versiones anteriores
lo rechazan (no lo leen mal). Todos los formatos se pueden dejar (ver
[Volver atrás](#volver-atrás)).

En el banco de almacenamiento, los cuatro juntos guardan entre un 21 y un
47 % menos, cargan hasta un 35 % más rápido y leen muchos registros entre
un 10 y un 24 % más rápido, con todos los resultados iguales
([mediciones](benchmarks.md#whole-validation-phase-13)).

## Antes de empezar

- **Detén el servidor** que usa el archivo: `grafeno storage` lo abre
  directamente. Un servidor en marcha también puede migrarse a sí mismo
  (`POST /v1/storage/migrations`, ver más abajo), entre las demás
  escrituras.
- **Espacio en disco**: `apply` copia antes el archivo
  (`<archivo>.before-<id>.redb`, comprobado antes de cambiar nada), y
  reescribir necesita sitio para las páginas nuevas mientras las viejas
  siguen en uso: cuenta con el doble del archivo.
- **Tiempo**: en 100.000 entidades de catálogo (1 GiB), una migración
  completa con compactación tardó alrededor de un minuto.
- **Clústeres**: todos los miembros deben ejecutar esta versión antes de
  que alguno escriba un formato nuevo (ver [Clústeres](#clústeres)).

## 1. Mirar

```bash
grafeno storage status --config /etc/grafeno/grafeno.toml
```

Muestra el archivo, el espacio que devolvería una compactación, los
namespaces sin diccionarios o sin política de indexación, y las migraciones
registradas. `grafeno storage stats` muestra cada tabla.

## 2. Planificar

```bash
grafeno storage plan --config /etc/grafeno/grafeno.toml \
  --encoding compressed --reindex-existing --fulltext postings \
  --vector-links numbers --indexing automatic --verify
```

`plan` no cambia nada: lista los pasos por namespace y estima los registros
que reescribe cada uno. Las opciones:

| Opción | Qué hace |
| --- | --- |
| `--encoding compressed` | Entrena diccionarios y reescribe registros, textos y registros de cambios comprimidos (`json` vuelve atrás; `envelope` escribe sobres sin comprimir) |
| `--reindex-existing` | Reconstruye todos los índices, en orden de clave; los de texto completo, en el formato de `--fulltext` |
| `--fulltext postings\|entries` | El formato de los índices de texto completo que se construyan desde ahora (con `--reindex-existing`, también los que ya existen) |
| `--vector-links numbers\|ids` | Compacta cada espacio vectorial en este formato |
| `--indexing automatic\|hybrid\|manual` (o `--indexing-policy <json>`) | Da esa política a los namespaces y construye los índices que quiere para sus datos |
| `-n <namespace>` | Solo estos namespaces (todos por defecto) |
| `--verify` | Comprueba cada namespace al final y compara un digest de sus registros con el de antes |
| `--compact` | Compacta el archivo después (`vacuum --maximum`) |
| `--batch-size <n>` | Registros por transacción (10.000) |
| `--json` | Informes en JSON |

## 3. Aplicar

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml \
  --encoding compressed --reindex-existing --fulltext postings \
  --vector-links numbers --verify --compact
```

Hace la copia del archivo, lo migra por lotes e informa de lo que ocupa
cada tabla antes y después. Cada lote confirma su punto de control: si el
proceso se detiene, el archivo es válido y queda migrado en parte, y

```bash
grafeno storage resume --config /etc/grafeno/grafeno.toml
```

lo termina. Ejecutar `apply` otra vez con las mismas opciones no cambia
nada. `grafeno storage verify` vuelve a comprobar los namespaces cuando
quieras.

Los scripts de `packaging/scripts` hacen los pasos 1–3 para un servicio,
deteniéndolo y arrancándolo alrededor:

| Dónde | Script |
| --- | --- |
| Linux (systemd) | `sudo packaging/scripts/storage-upgrade.sh [instancia] [opciones…]` |
| Windows (el servicio `Grafeno`) | `packaging\scripts\storage-upgrade.ps1 [-Options …]`, como administrador |
| Un contenedor o un servicio de Compose | `packaging/scripts/storage-upgrade-container.sh <contenedor> [opciones…]` o `--compose <servicio>` |

Sin opciones ejecutan la migración del ejemplo de arriba; con opciones,
esas. Preguntan antes de detener el servicio (`--yes` o `-Yes` no
pregunta).

### En un servidor en marcha

Los propietarios pueden hacer lo mismo a través del servidor, sin
detenerlo: `POST /v1/storage/migrations` con `{"options": {...},
"dry_run": true}` planifica, y sin `dry_run` la ejecuta a través del
escritor, lote a lote, entre las demás escrituras; `GET
/v1/storage/migrations` las lista (rechazado en un miembro de clúster, cuyo
archivo se migra con su servidor detenido). `POST /v1/storage/compact`
devuelve el espacio libre sin detenerse: las peticiones esperan cada
pasada, una fracción de segundo.

## Volver atrás

| Para dejar | Ejecuta | El archivo vuelve a |
| --- | --- | --- |
| Registros comprimidos | `[storage] compression = "off"`, después `grafeno storage apply --encoding json --verify` | el layout sin sobres |
| Postings de texto completo | `[storage] fulltext = "entries"`, después `grafeno storage apply --fulltext entries --reindex-existing --verify` | el layout sin postings |
| Enlaces vectoriales por número | `[storage] vector_links = "ids"`, después `grafeno storage apply --vector-links ids --verify` | el layout sin números |
| Un namespace automático | `ALTER NAMESPACE x SET INDEXING {mode: 'manual'}` (sus índices se quedan; borra los que no quieras) | (sin layout) |

El ajuste impide que el servidor vuelva a escribir el formato; la migración
reescribe lo que hay. Dejados los tres en todos los namespaces, el archivo
vuelve al layout 18 (19 con hiperaristas), que abren las versiones
anteriores. Restaurar la copia que hizo `apply` también vuelve atrás,
perdiendo lo escrito después.

## Contenedores y Compose

La imagen ejecuta cualquier comando de `grafeno`, así que el volumen de un
contenedor detenido se migra con la misma imagen:

```bash
docker stop grafeno
docker run --rm --volumes-from grafeno ghcr.io/grafenodb/grafeno:<versión> \
  storage apply --config /data/grafeno.toml --encoding compressed \
  --reindex-existing --fulltext postings --vector-links numbers --verify --compact
docker start grafeno
```

Con Compose: `docker compose stop grafeno`, después `docker compose run
--rm grafeno storage apply --config /data/grafeno.toml …`, y después
`docker compose start grafeno`.

## Clústeres

Los miembros se pasan los registros de forma lógica, así que cada uno
puede guardarlos a su manera, pero un miembro que se queda atrás recibe una
instantánea del archivo de otro, que una versión anterior rechaza en cuanto
guarda un formato nuevo. Por eso:

1. Actualiza todos los miembros a esta versión, de uno en uno, con los
   formatos nuevos desactivados en los ajustes de cada uno:

   ```toml
   [storage]
   compression = "off"
   fulltext = "entries"
   vector_links = "ids"
   ```

2. Cuando todos la ejecuten, quita esas tres líneas (o ponlas en `auto`,
   `postings` y `numbers`) y reinicia los miembros de uno en uno.
3. Migra el archivo de cada miembro con su servidor detenido, de uno en
   uno, esperando a que se ponga al día antes del siguiente
   ([procedimientos de clúster](cluster-runbooks.md#storage-migrations)).

## Lo que no se migra

Las hiperaristas tienen su propio registro binario. Las propiedades de
aristas e hiperaristas nunca se indexan solas. Las exportaciones y el
registro de replicación son lógicos e iguales en todos los formatos.
