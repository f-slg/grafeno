# Instalar Grafeno

**Español** | [English](install.md)

Esta guía instala **el motor**: el programa `grafeno`, como un servicio que
arranca con el sistema. No tiene interfaz gráfica, como no la tiene un
servidor de bases de datos: se trabaja con él desde su consola
(`grafeno shell`), su API HTTP, MCP o cualquier cliente. **Grafeno Studio**,
la interfaz gráfica, es un producto aparte con sus propios instaladores, que
se conecta a los motores mediante su API.

## El servidor Grafeno

Cualquier forma de instalar el servidor da el mismo programa `grafeno`: el
servidor HTTP, el servidor MCP, la consola y los comandos de administración,
y nada más. Los instaladores además lo ejecutan como un servicio que arranca
con el sistema.

| Sistema | Archivo | Qué deja preparado |
| ------- | ------- | ------------------ |
| Windows 10/11, Server 2019+ (x64) | `grafeno-<version>-windows-x64-setup.exe`, o `winget install GrafenoDB.Grafeno` | `C:\Program Files\Grafeno`, el servicio `Grafeno`, el PATH, accesos en el menú Inicio |
| Debian, Ubuntu y derivados (amd64, arm64) | El repositorio APT de Grafeno, o `grafeno_<version>-1_<arch>.deb` | `/usr/bin/grafeno`, el usuario `grafeno`, la instancia por defecto y su servicio systemd |
| Fedora, RHEL, Rocky, Alma, Oracle Linux, Amazon Linux (x86_64, aarch64) | El repositorio DNF de Grafeno, o `grafeno-<version>-1.<arch>.rpm` | lo mismo |
| Cualquier Linux (x86_64, aarch64) | `grafeno-<arch>-unknown-linux-musl.tar.gz`, o `install.sh` | el binario; el servicio con `--service` |

El binario de Linux es estático (musl): el mismo archivo funciona en
cualquier distribución, sea cual sea su versión de glibc.

Después de instalarlo, el motor atiende en `127.0.0.1:7810`. Su consola, un
cliente o Grafeno Studio se conectan con el token que generó el instalador:

```bash
grafeno config token
```

(En Linux, como root: `sudo grafeno config token`.) `grafeno doctor` revisa
la instalación: la configuración y sus permisos, la carpeta de datos, la
versión de formato de la base, el espacio libre en disco, el puerto y el
servicio.

### El instalador de una línea: cualquier Linux, AlmaLinux y RHEL incluidos

```bash
curl -fsSL https://raw.githubusercontent.com/grafenodb/grafeno/main/install.sh | sudo sh
```

Como root, reconoce la distribución en `/etc/os-release` y el procesador
(x86_64 o aarch64), agrega el repositorio firmado de Grafeno e instala el
paquete con el gestor de paquetes del sistema, así las actualizaciones llegan
con las del sistema (`dnf upgrade`, `apt upgrade`). El resultado es el mismo
que instalar el paquete a mano: el usuario `grafeno`, la instancia por
defecto y el servicio systemd, en marcha.

| Distribución | Qué instala |
| --- | --- |
| RHEL, AlmaLinux, Rocky, Oracle Linux, CentOS Stream, Fedora, Amazon Linux | el repositorio DNF y el `.rpm`, con `dnf` (o `yum`) |
| Debian, Ubuntu y sus derivados | el repositorio APT y el `.deb`, con `apt` |
| Cualquier otra | el binario estático en `/usr/local/bin` (agrega `--service` para el servicio) |

Si no puede llegar al repositorio (o con `--no-repo`), instala en su lugar
el archivo del paquete del release. Sin root (sin `sudo`), o con `--binary`,
instala el binario en `~/.local/bin`; `--service` agrega entonces un servicio
systemd **de usuario**, con su configuración en
`~/.config/grafeno/grafeno.toml` y sus datos en `~/.local/share/grafeno`:

```bash
curl -fsSL https://raw.githubusercontent.com/grafenodb/grafeno/main/install.sh | sh -s -- --service
```

Cada archivo que descarga se comprueba contra el SHA-256 publicado con el
release, y contra su firma minisign cuando se conoce una clave
(`GRAFENO_MINISIGN_KEY`, con `minisign` instalado); si no coinciden, se
detiene. En sistemas con SELinux etiqueta el binario que instala para que
systemd pueda ejecutarlo. Opciones, como flags o variables de entorno (para
instalaciones desatendidas): `--version 0.6.2` (`GRAFENO_VERSION`), `--binary`
(`GRAFENO_METHOD=binary`), `--no-repo` (`GRAFENO_REPO=0`), `--prefix DIR`
(`GRAFENO_PREFIX`), `--service`, `--no-start`; `GRAFENO_BASE_URL` y
`GRAFENO_REPO_URL` lo apuntan a espejos.

### Debian y Ubuntu

Desde el repositorio (lo que hace el instalador de una línea):

```bash
sudo install -d /etc/apt/keyrings && curl -fsSL https://grafenodb.github.io/grafeno/grafeno.asc | sudo tee /etc/apt/keyrings/grafeno.asc >/dev/null
```

```bash
echo "deb [signed-by=/etc/apt/keyrings/grafeno.asc] https://grafenodb.github.io/grafeno/deb stable main" | sudo tee /etc/apt/sources.list.d/grafeno.list
```

```bash
sudo apt update && sudo apt install grafeno
```

O un paquete descargado:

```bash
sudo apt install ./grafeno_0.6.2-1_amd64.deb
```

### Fedora, RHEL y derivados

Desde el repositorio (lo que hace el instalador de una línea):

```bash
sudo curl -fsSL https://grafenodb.github.io/grafeno/grafeno.repo -o /etc/yum.repos.d/grafeno.repo
```

```bash
sudo dnf install grafeno
```

Los paquetes y los metadatos del repositorio están firmados; `dnf` pide
confiar en la clave la primera vez (`gpgkey` en `grafeno.repo`). Un paquete
descargado no está firmado (la copia del repositorio sí): instálalo con
`--nogpgcheck` después de comprobar su SHA-256:

```bash
sudo dnf install --nogpgcheck ./grafeno-0.6.2-1.x86_64.rpm
```

#### Qué hacen los paquetes

- Crean el usuario de sistema `grafeno` y `/var/lib/grafeno` (sus datos).
- En una primera instalación, crean la **instancia por defecto**
  (`grafeno setup`): `/etc/grafeno/grafeno.toml` con un token nuevo, legible
  solo por root y el grupo `grafeno`, y el servicio systemd `grafeno`,
  habilitado y en marcha. Las actualizaciones conservan la configuración y
  reinician cada instancia en marcha.
- Ejecutan el servicio aislado, de modo que puede escribir su carpeta de
  datos y nada más (`systemd-analyze security grafeno` le da 1.3, "OK"), y
  confinado: el `.deb` carga un perfil de **AppArmor** (aplicado); el `.rpm`
  instala un módulo de **SELinux** (el dominio `grafeno_t` y las etiquetas
  del programa, la configuración, los datos y los puertos 7810-7819; por
  ahora el dominio es permisivo: registra y no deniega nada).
- No instalan nada gráfico: ni entrada de menú, ni icono, ni dependencias de
  un entorno de escritorio.

```bash
systemctl status grafeno
```

```bash
journalctl -u grafeno -f
```

Quitar el paquete detiene todas las instancias y conserva `/etc/grafeno` y
`/var/lib/grafeno`. Purgar el `.deb` (`apt purge grafeno`) los elimina, como
espera Debian: haz antes un `grafeno backup` si los datos importan. Con el
`.rpm` (que no tiene purga), `grafeno instances drop <nombre> --purge`
elimina los datos de una instancia antes de quitar el paquete.

### Instancias: `grafeno setup`

Una instancia es un archivo de configuración, una carpeta de datos y un
servicio: un servidor de bases de datos entre otros en la misma máquina. Los
paquetes crean la instancia por defecto; `grafeno setup` crea otras, y
pregunta lo que sus flags dejan abierto:

```bash
sudo grafeno setup --instance team
```

Pregunta la carpeta de datos (`/var/lib/grafeno/team`), el puerto (el
siguiente libre después del 7810), si otros equipos pueden conectarse, y el
primer administrador (un superusuario que inicia sesión con contraseña);
luego escribe `/etc/grafeno/team.toml` (con un token nuevo), crea la base y
el administrador, y habilita e inicia `grafeno@team.service`. En modo
desatendido, cada respuesta es un flag, o una línea de un archivo de
respuestas:

```bash
sudo grafeno setup --unattended --instance team --data /srv/grafeno-team --port 7820 --network --admin root --admin-password-file /root/pw
```

```toml
# answers.toml, for grafeno setup --answers answers.toml --unattended
instance = "team"
data = "/srv/grafeno-team"
port = 7820
network = true
durability = "eventual"
memory_mb = 1024
admin = "root"
admin_password_file = "/root/pw"
```

Una carpeta de datos fuera de `/var/lib/grafeno` se agrega a los
`ReadWritePaths` del servicio (un drop-in), al perfil de AppArmor
(`local/grafeno`) y a las etiquetas de SELinux. `--no-admin` deja solo el
token (hasta que `grafeno users create` cree una cuenta); `--no-start`
habilita el servicio sin iniciarlo.

```bash
grafeno instances
```

```text
NAME         ADDRESS                SERVICE                  DATABASE
default      127.0.0.1:7810         running                  /var/lib/grafeno/grafeno.redb
team         0.0.0.0:7820           running                  /srv/grafeno-team/grafeno.redb
```

Cada instancia tiene su propia configuración, datos, puerto y registros
(`journalctl -u grafeno@team`). `sudo grafeno instances drop team` detiene y
elimina una (su servicio y su configuración; con `--purge`, también sus
datos).

### Las actualizaciones protegen los datos

Cuando una versión nueva abre una base cuya versión de formato es anterior
(una actualización que cambia el formato del archivo), primero copia el
archivo, tal como está, a `grafeno.layout-<anterior>.redb` a su lado, y solo
entonces lo actualiza. Si no puede hacer la copia (no hay espacio en el
disco), el servidor no arranca y el archivo queda intacto; `grafeno doctor`
avisa con tiempo cuando falta espacio libre. Se conserva una copia por
instancia (la de la siguiente actualización la reemplaza); `grafeno doctor`
la muestra con su tamaño, para borrarla cuando ya no haga falta.
`copy_before_upgrade = false` en la configuración la desactiva.

Para volver a la versión anterior después de una actualización así:

```bash
sudo grafeno instances rollback default
```

```bash
sudo dnf downgrade grafeno
```

(o `sudo apt install grafeno=<version>-1`). El primer comando detiene el
servicio y restaura la copia (lo escrito desde entonces se guarda aparte
como `grafeno.before-rollback-<momento>.redb`); instalar la versión anterior
lo vuelve a iniciar.

Una base escrita por una versión anterior guarda lo que tiene en los
formatos en que se escribió. [La guía de migración del almacenamiento](migracion-almacenamiento.md)
la lleva a los actuales (más pequeños y rápidos) con `grafeno storage
apply`, y de vuelta; `packaging/scripts` lo envuelve para un servicio de
systemd, el servicio de Windows y un contenedor.

### Windows

Ejecuta `grafeno-<version>-windows-x64-setup.exe` (pide permisos de
administrador), o `winget install GrafenoDB.Grafeno`. Pregunta:

- la **carpeta del programa** (`C:\Program Files\Grafeno` por defecto);
- la **carpeta de datos**, donde el servicio guarda su base
  (`C:\ProgramData\Grafeno\data` por defecto; otro disco sirve);
- el **puerto** (7810 por defecto);
- **quién puede conectarse**: solo este equipo (`127.0.0.1`), o también otros
  equipos (todas las interfaces de red, con una regla de firewall para el
  puerto); en ambos casos cada petición necesita el token o una cuenta;
- la **cuenta con la que corre el servicio**: `NT SERVICE\Grafeno`, una
  cuenta virtual que solo puede usar las carpetas de Grafeno (la opción por
  defecto), o LocalSystem;
- el **primer administrador**: un nombre y una contraseña (o ninguno, y
  mientras tanto sirve el token);
- si **ejecutar Grafeno como servicio de Windows** (arranca con Windows) y
  **agregar grafeno al PATH del sistema**.

Escribe `C:\ProgramData\Grafeno\grafeno.toml` (dirección, datos, un token
nuevo) e inicia el servicio `Grafeno`. El menú Inicio recibe *Grafeno Shell*
(conectada al servicio) y *Grafeno settings*. El servicio escribe sus eventos
en el Visor de eventos (Registros de Windows → Aplicación, origen `Grafeno`)
y en `C:\ProgramData\Grafeno\grafeno.log`, que pasa a `grafeno.log.1` al
llegar a 10 MiB.

En modo desatendido (scripts, aprovisionamiento), las mismas respuestas son
parámetros:

```powershell
.\grafeno-0.6.2-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /DIR="C:\Grafeno" /DATADIR="D:\GrafenoData" /PORT=7810 /NETWORK=0 /ACCOUNT=virtual /ADMIN=admin /ADMINPASSWORD="..." /TASKS="service,path"
```

`/NETWORK=1` escucha en todas las interfaces y abre el puerto en el
firewall; `/ACCOUNT=system` ejecuta el servicio como LocalSystem;
`/LOG=setup.log` guarda un registro de la instalación.

Administra el servicio como cualquier otro (`services.msc`, o PowerShell como
administrador):

```powershell
Restart-Service Grafeno
```

Para actualizar, ejecuta el instalador nuevo sobre el anterior (o
`winget upgrade GrafenoDB.Grafeno`): detiene el servicio, reemplaza el
programa, conserva la configuración, los datos y la cuenta del servicio (no
vuelve a preguntar por ellos) e inicia el servicio. Un `grafeno.exe` que
otros programas siguen ejecutando (una conexión MCP, una consola) no lo
detiene: el binario anterior se aparta, esos programas siguen con la
versión anterior hasta que se reinician, y la siguiente actualización o el
desinstalador lo borran. Desinstalar
(Configuración → Aplicaciones) elimina el programa, el servicio, la regla de
firewall y la entrada del PATH, y pregunta si eliminar también la
configuración y los datos (por defecto, no); en modo desatendido,
`unins000.exe /VERYSILENT` los conserva y
`unins000.exe /VERYSILENT /PURGE=1` los elimina.

Sin el instalador, `grafeno-x86_64-pc-windows-msvc.zip` trae solo
`grafeno.exe`; como administrador, `grafeno setup` crea la configuración, el
primer administrador y el servicio en un solo paso, o a mano:

```powershell
grafeno config init
```

```powershell
grafeno service install --account "NT SERVICE\Grafeno"
```

(La cuenta virtual necesita entonces permiso de modificación sobre
`C:\ProgramData\Grafeno` y la carpeta de datos, que el instalador concede.)

### Imagen de contenedor

Cada release publica el motor como imagen de contenedor para linux/amd64 y
linux/arm64, con su procedencia y SBOM:
`ghcr.io/grafenodb/grafeno:<versión>` (también `:<mayor>.<menor>` y
`:latest`). Contiene el binario estático de la release, se ejecuta con un
usuario sin privilegios (uid 10001), guarda todo en el volumen `/data` y
escucha en el 7810 (`packaging/docker`).

```sh
docker run -d --name grafeno -p 127.0.0.1:7810:7810 -v grafeno-data:/data ghcr.io/grafenodb/grafeno:0.6.2
docker exec grafeno grafeno config token --path /data/grafeno.toml
```

El primer inicio crea `/data/grafeno.toml` con un token nuevo (que nunca
aparece en los registros) y la base de datos `/data/grafeno.redb`; el
segundo comando muestra el token. El servidor escucha en todas las
interfaces del contenedor, así que siempre tiene token: publica el puerto
en 127.0.0.1, como arriba, salvo que otras máquinas deban alcanzarlo.
Otras formas de iniciarlo:

- `-e GRAFENO_TOKEN=<token>`: ese token, con la base de datos en `/data` y
  sin archivo de configuración.
- `-e GRAFENO_CONFIG=/etc/grafeno/grafeno.toml` con ese archivo montado:
  tu propia configuración (el ejemplo de clúster de `packaging/compose` lo
  hace así).

Cualquier otro comando ejecuta `grafeno` dentro: `docker exec -it grafeno
grafeno shell --config /data/grafeno.toml`, `docker exec grafeno grafeno
backup --config /data/grafeno.toml /data/backup.redb` (cópiala fuera con
`docker cp`). `docker stop` lo detiene limpiamente; el volumen conserva los
datos entre reinicios y nuevas versiones de la imagen.

### Microsoft Store

GrafenoDB también está empaquetado para Microsoft Store
([ficha](https://apps.microsoft.com/detail/9PH0179H0JL5)): se instala para
tu cuenta, sin permisos de administrador, y la Store lo mantiene al día.
Ejecuta Grafeno como un programa tuyo, no como servicio.

- **Iniciar y detener**: GrafenoDB en el menú Inicio abre una consola que
  sirve tu base de datos en `http://127.0.0.1:7810`, solo para este
  equipo, y dice dónde están los datos y cómo usarlo; Ctrl+C o cerrar la
  ventana lo detiene. En PowerShell o CMD, `grafeno serve` (o `grafeno` a
  secas) hace lo mismo. El primer inicio crea tu configuración con un
  token nuevo: `grafeno config token` lo muestra.
- **La línea de comandos**: `grafeno` funciona en PowerShell y CMD como
  con el instalador: `grafeno shell` (se conecta a tu servidor), `grafeno
  doctor`, `grafeno mcp --url http://127.0.0.1:7810 --token <token>`,
  `grafeno --help` para lo demás. No se añade al PATH del sistema: Windows
  lo encuentra a través del paquete.
- **Tus datos**: la configuración en `%USERPROFILE%\GrafenoDB\grafeno.toml`
  y la base de datos en `%USERPROFILE%\GrafenoDB\data\grafeno.redb`, que
  solo tu cuenta puede leer. Las actualizaciones los conservan, y
  **desinstalar GrafenoDB también los conserva**: borra esa carpeta para
  eliminarlos.
- **Copia y restauración**: `grafeno backup <archivo nuevo>` (el servidor
  puede seguir en marcha). Para restaurar, detén el servidor, aparta
  `%USERPROFILE%\GrafenoDB\data\grafeno.redb`, ejecuta `grafeno restore
  <copia> %USERPROFILE%\GrafenoDB\data\grafeno.redb` (verifica la copia y
  nunca reemplaza un archivo) y vuelve a iniciarlo.
- **Desde la instalación con el instalador**: `grafeno migrate` muestra lo
  que copiaría sin cambiar nada; `grafeno migrate --apply` copia la base
  de datos del servicio (una copia coherente, verificada al restaurarla) a
  tu configuración, en el siguiente puerto libre mientras el servicio
  ocupe el 7810. El servicio y sus archivos quedan como estaban; leer su
  configuración requiere un administrador, o su token con `--token`.
- **Las dos instaladas**: el servicio del instalador y la versión de la
  Store guardan configuración y datos separados, y solo una puede escuchar
  en un puerto. Si el puerto está ocupado, `grafeno serve` dice por qué
  (el servicio del instalador, otro Grafeno, otro programa) y que los
  datos no están afectados; sirve en otro puerto con `--addr
  127.0.0.1:7811`.

A diferencia del instalador, la versión de la Store no tiene servicio (no
arranca con Windows; `grafeno setup` y `grafeno service` lo indican) y no
escribe nada en `C:\ProgramData`, el PATH del sistema ni el firewall. Si
no arranca: `grafeno doctor` revisa la configuración, las carpetas y el
puerto.

### Dónde queda cada cosa

| Qué | Linux (paquetes) | Windows (instalador) |
| --- | ---------------- | -------------------- |
| El programa | `/usr/bin/grafeno` | `C:\Program Files\Grafeno\grafeno.exe` |
| Configuración, instancia por defecto | `/etc/grafeno/grafeno.toml` | `C:\ProgramData\Grafeno\grafeno.toml` |
| Configuración, otras instancias | `/etc/grafeno/<nombre>.toml` | (una instancia) |
| Datos, instancia por defecto | `/var/lib/grafeno/grafeno.redb` | `C:\ProgramData\Grafeno\data\grafeno.redb` |
| Datos, otras instancias | `/var/lib/grafeno/<nombre>/grafeno.redb` | |
| Copia guardada antes de actualizar el formato | `grafeno.layout-<anterior>.redb` junto a la base | lo mismo |
| El servicio | `grafeno.service`, `grafeno@<nombre>.service` | el servicio `Grafeno` |
| Registros | journald (`journalctl -u grafeno`) | Visor de eventos (Aplicación, `Grafeno`), `C:\ProgramData\Grafeno\grafeno.log` |
| Confinamiento | aislamiento de systemd; AppArmor `/etc/apparmor.d/grafeno`; módulo SELinux `grafeno` | la cuenta virtual `NT SERVICE\Grafeno` |
| Scripts del paquete | `/usr/share/grafeno/setup.sh`, `stop-all.sh` | |

## Un clúster de servidores

Tres (o cinco) servidores pueden tener los mismos datos y seguir atendiendo
cuando uno falla (fases 13.2 y 13.3). Cada uno recibe la misma sección
`[cluster]` en su `grafeno.toml`, con su propio `id` y su propia `addr`:

```toml
[cluster]
id = 1                         # 2 and 3 on the others
addr = "10.0.0.1:7811"         # where this member listens for the others
secret = "a long random string, the same on every member"
voters = [1, 2, 3]             # the first members; [] on a member that joins later
peers = [                      # addr: the members' port; api: the HTTP API, for forwarding
  { id = 1, addr = "10.0.0.1:7811", api = "10.0.0.1:7810" },
  { id = 2, addr = "10.0.0.2:7811", api = "10.0.0.2:7810" },
  { id = 3, addr = "10.0.0.3:7811", api = "10.0.0.3:7810" },
]
```

Inicia los tres: eligen un líder en cerca de un segundo. Envía peticiones a
cualquier miembro: un seguidor reenvía las escrituras al líder (con `api` en
`peers`; sin ella, responde 421 `not_leader` con el nombre del líder), y las
lecturas las atiende el propio miembro. Una lectura puede pedir más con la
cabecera `x-grafeno-consistency`: `bounded` va al líder cuando el miembro
está muy atrasado, `linearizable` ve cada escritura confirmada antes de ella.
Cada respuesta lleva `x-grafeno-position`; una petición con
`x-grafeno-after: N` espera hasta que su miembro haya aplicado N (leer tus
propias escrituras). Una escritura GQ enviada con la cabecera
`Idempotency-Key` se ejecuta una vez, por muchas veces que se reintente. La
consola (`--url` con varias direcciones, separadas por comas) y el SDK de
TypeScript (`url: [...]`) pasan a otro miembro cuando uno falla y leen sus
propias escrituras. Cuando el líder muere, las escrituras se reanudan en
cerca de medio segundo.

Una lectura costosa (con un costo estimado desde `split_cost` en
`[cluster]`, 200 000 por defecto, tal como lo muestra `EXPLAIN`) se reparte
entre los miembros: cada uno ejecuta una parte en la misma posición, y el
miembro consultado une las partes en las mismas filas que devuelve un solo
servidor. `x-grafeno-split: on` reparte una lectura siempre que su forma lo
permite, `off` nunca. Los miembros que pueden tomar partes necesitan `api` en
`peers`.

Las escrituras de un grupo pasan por un líder a la vez. Para escribir más,
usa más grupos, cada uno con su propio líder y su propio archivo de base
(`<db>.group-<id>.redb`) en sus votantes:

```toml
[cluster]
# … as above, then:
groups = [{ id = 1, voters = [1, 2, 3] }, { id = 2, voters = [1, 2, 3] }]
```

Los namespaces viven en el grupo 0 hasta que se colocan en otro:

```bash
curl -X POST http://10.0.0.1:7810/v1/cluster/placement -H "Authorization: Bearer …" -H 'content-type: application/json' -d '{"namespace": "vault", "group": 1}'
```

Un namespace que ya tiene datos se mueve sin dejar de atender: sus
escrituras se pausan unas decenas de milisegundos (responden que está
ocupado; los clientes reintentan) y no se pierde ninguna. Cualquier miembro
acepta peticiones para cualquier namespace. Respalda el archivo de cada grupo
(`GET /v1/backup?group=1`; los respaldos pueden hacerse en un seguidor).
`grafeno cluster status --url http://10.0.0.1:7810 --token …` (`--group 1`
para otro grupo) muestra la vista de un miembro, con elecciones, cambios de
líder, snapshots, el formato de entrada que escribe el grupo, qué ejecuta
cada miembro y, en el líder, el atraso de cada miembro; `/v1/metrics` tiene
lo mismo como series `grafeno_cluster_*`, y Grafeno Studio una vista
Cluster; `grafeno cluster voters 1 2 3 4` (en el líder) cambia los miembros,
con el nuevo listado en los `peers` de cada miembro e iniciado con
`voters = []`; `grafeno cluster compact` toma un snapshot de la base de un
miembro y recorta su log. Cada miembro guarda su estado Raft en `<db>.raft` y
sus snapshots en `<db>.snapshots/`.

Un clúster de tres miembros con compose, configuraciones con systemd y con
servicios de Windows, y los procedimientos para perder un miembro, perder la
mayoría, reemplazar un disco y actualizar están en
[cluster-runbooks.md](cluster-runbooks.md) (en inglés).

Por ahora: el tráfico entre miembros se autentica con el secreto pero no se
cifra (mantenlos en una red privada); las importaciones van a un solo
servidor antes de que inicie un clúster. Los webhooks y el trabajo en segundo
plano (extracción, resúmenes) se ejecutan en el líder, y un líder nuevo los
retoma.

## Cuentas

Un servidor nuevo está abierto para cualquiera que llegue a él (bien en tu
propio equipo) hasta que tenga cuentas, o un token en `grafeno.toml`. Crea la
primera cuenta, un superusuario, con el servidor detenido o a través de él:

```bash
grafeno users create admin --superuser --config /etc/grafeno/grafeno.toml
```

(En un servidor abierto, Grafeno Studio también ofrece crearla al
conectarse.) Luego crea las personas que inician sesión, con permisos por
namespace, y cuentas de servicio para agentes y aplicaciones, que usan
claves de API:

```bash
grafeno users create ana --grant notes:write --config /etc/grafeno/grafeno.toml
```

```bash
grafeno users create indexer --service --grant "team-*:write" --config /etc/grafeno/grafeno.toml
```

Los usuarios inician sesión desde Studio, la consola
(`grafeno shell --url … --user ana`) o la API (`POST /v1/auth/signin`), y
pueden crear sus propias claves de API, limitadas a algunos namespaces o a
lectura. `grafeno users password`, `disable`, `enable` y `delete` los
administran. Las claves de antes de la 14.1 siguieron funcionando: cada una
pasó a ser una cuenta de servicio con su nombre. El token de
`grafeno.toml`, si existe, sigue pudiendo todo: guárdalo para emergencias.
`[auth]` (más abajo) fija cuánto duran las sesiones y cuándo los inicios de
sesión fallidos bloquean una cuenta.

Los roles (14.2) agrupan privilegios: define uno con `PUT /v1/roles/{nombre}`
(por ejemplo, leer todos los namespaces `team-*` menos `team-secret`, o ver
solo las métricas, para un agente de monitorización) y dáselo a cuentas con
`PATCH /v1/accounts/{nombre}` y `{"roles": [...]}`. Un rol llamado `public`
es de todos. El README del servidor lista los privilegios.

Lo mismo en GQ (14.3), desde la consola o la vista Scripts de Studio, con
una cuenta que pueda administrar roles:

```text
CREATE ROLE team_reader;
GRANT read, export ON NAMESPACE 'team-*' TO team_reader;
DENY read ON NAMESPACE 'team-secret' TO team_reader;
GRANT ROLE team_reader TO ana;
```

o desde la línea de comandos
(`grafeno grants grant read --on namespace:team-* --to team_reader`,
`grafeno roles show team_reader`), y en la vista Access de Studio.

Los permisos llegan a etiquetas, propiedades y registros (14.4):
`DENY read ON NODES Salary IN crm TO team_reader` oculta esos nodos en todas
partes, `DENY read ON PROPERTY Person.email IN crm` oculta una propiedad, y
`RESTRICT team_reader ON NAMESPACE crm NODES Customer WHERE tenant = $account.tenant`
limita cada cuenta a los clientes de su organización
(`ALTER USER ana SET ATTRIBUTE tenant = 'acme'`). Lo oculto está ausente,
como si no existiera.

Cada evento de seguridad va al registro de auditoría (14.5): inicios de
sesión y sus fallos, bloqueos, claves, sesiones, cambios en cuentas y roles,
peticiones rechazadas. Léelo con una cuenta que tenga el privilegio `audit`
(`GET /v1/audit`, `?format=jsonl` para guardar una copia); `[audit]` fija
cuánto se conserva:

```toml
[audit]
max_entries = 10000000
max_age_days = 365
```

## Respaldos

Un respaldo es una copia consistente de todo el archivo de la base (cada
namespace, y las claves de API), hecha mientras el servicio sigue en marcha:

```bash
grafeno backup grafeno-backup.redb --config /etc/grafeno/grafeno.toml
```

(En Windows, la configuración está en `C:\ProgramData\Grafeno\grafeno.toml`;
`grafeno config path` muestra dónde.) Para restaurar, detén el servicio,
pon la copia donde apunta `db` en `grafeno.toml` y vuelve a iniciarlo. Antes
de usar un archivo que puede estar dañado (un disco que falla, una mala
copia), revísalo con el servicio detenido:

```bash
grafeno check --db grafeno-backup.redb
```

Verifica cada página contra su suma de comprobación, y luego los índices.
Las exportaciones (`grafeno export`) son el otro tipo de copia: JSON Lines,
legibles y portables entre versiones, pero sin las claves.

**Lo que ocupa.** `grafeno storage stats` lee el archivo de un servidor
detenido (`--config` o `--db`) y muestra cada tabla (entradas, los bytes
que guardan sus hojas, los metadatos del árbol B, el espacio perdido dentro
de las páginas), el tamaño del archivo, las páginas en uso y las libres
que una compactación podría devolver; con `--namespaces`, los registros de
cada namespace y sus bytes (los lee todos), y `--json` para scripts. Un
servidor en marcha responde lo mismo en `GET /v1/storage` (propietarios;
`?namespaces=true` para los namespaces), con el trabajo pendiente en
`pending`.

```bash
grafeno storage stats --config /etc/grafeno/grafeno.toml --namespaces
```

**Espacio.** El archivo no se reduce solo: lo que liberan los borrados y
las reescrituras (un namespace eliminado, un catálogo cargado de nuevo) lo
reutilizan las escrituras siguientes, pero no se devuelve al sistema. Con el
servicio detenido, `grafeno vacuum` compacta el archivo en su sitio y
devuelve ese espacio:

```bash
grafeno vacuum --config /etc/grafeno/grafeno.toml
```

No cambia nada de los datos, y cada uno de sus pasos es una transacción, así
que una interrupción deja un archivo entero. En sistemas de archivos que
guardan los archivos dispersos (la mayoría en Linux), las páginas liberadas
ya ocupaban poco disco real; ahí sobre todo reduce el tamaño aparente del
archivo, el que ven las copias y los respaldos. En un archivo de 6,1 GB con
dos cargas de catálogo tardó 81 segundos y lo dejó en 4,2 GB.

Las páginas que están solo en parte llenas se quedan como están. `grafeno
vacuum --maximum` también las compacta, de modo que vuelve además el
espacio perdido dentro de las páginas (`grafeno storage stats` lo muestra
como fragmentado): un archivo de 100.000 entidades de catálogo pasó de
1.028 MiB a 555 MiB con `vacuum` y a 403 MiB con `--maximum`, en unos 6
segundos en ambos casos. Las inserciones en las tablas compactadas van más
lentas un tiempo, hasta que sus páginas vuelven a dividirse.

**Poner el almacenamiento al día.** `grafeno storage` también migra un
archivo: reconstruye índices, reescribe los registros en otra codificación
y comprueba el resultado, en lotes que guardan hasta dónde llegaron, así que
una interrupción (un fallo, un kill, `Ctrl+C`) no pierde nada y `resume`
sigue desde ahí. Con el servicio detenido:

```bash
grafeno storage status --config /etc/grafeno/grafeno.toml
```

```bash
grafeno storage plan --config /etc/grafeno/grafeno.toml --reindex-existing --verify
```

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml --encoding compressed --reindex-existing --verify --compact
```

`status` muestra el archivo, lo pendiente (páginas libres que una
compactación devolvería, espacio perdido dentro de las páginas, una
migración en espera, namespaces sin diccionarios de compresión), los
diccionarios y cada migración registrada; un servidor al arrancar
registra lo mismo pendiente en su log. `plan` dice qué haría `apply` y no
cambia nada. `apply` primero copia el archivo a su lado
(`<archivo>.before-<id>.redb`, comprobado antes de cambiar nada;
`--no-backup` lo omite), luego migra (`--namespace` para solo algunos
namespaces, `--batch-size` registros por transacción), con `--verify`
comprueba cada namespace y que cada registro se lee exactamente como antes,
y con `--compact` termina con `vacuum --maximum`. `resume` lleva una
migración interrumpida hasta el final, y `verify` comprueba sin cambiar
nada. Cada comando acepta `--json`.

**Compresión.** Los valores (registros, textos, el historial de cambios,
la auditoría y el log de replicación) se comprimen al escribirse, con
Zstandard y un diccionario por namespace y tipo de valor, cuando ahorra al
menos un 12 %; todo se lee exactamente igual que antes. Un servidor entrena
en segundo plano los diccionarios que le faltan a un namespace en cuanto
tiene 1.000 valores de un tipo (`[background]
train_dictionaries_every_secs`, cada 600 segundos), así que lo que se
escribe después ya se comprime. `--encoding compressed` los entrena en el
momento y reescribe lo que ya está guardado: en 100.000 entidades de
catálogo, los nodos ocuparon 10,3 MiB en lugar de 49,2 y el archivo
entero, con `--reindex-existing --compact`, 311 MiB en lugar de 1.028.
Para guardar los valores tal cual, desactívala:

```toml
[storage]
compression = "off"
```

Un archivo pasa al layout 20 con su primer valor comprimido: las versiones
anteriores lo rechazan. Para volver a una de ellas, desactiva la compresión
y reescribe todo el archivo en JSON, lo que le devuelve su layout anterior
(o restaura el respaldo hecho antes):

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml --encoding json --verify
```

En un clúster, deja `compression = "off"` hasta que todos los miembros
ejecuten esta versión: un miembro envía a otro que se ha quedado atrás una
instantánea de su archivo, y un archivo comprimido es uno que las versiones
anteriores rechazan.

Los índices de texto completo guardan sus postings en un formato más
pequeño (una entrada por término y nodo): los índices nuevos y los
reconstruidos lo usan, y el primero lleva el archivo al layout 21, que las
versiones anteriores rechazan. `--reindex-existing` reconstruye en él los
índices que ya existen. `[storage] fulltext = "entries"` sigue
construyendo el formato anterior, y esto devuelve un archivo a su layout
anterior:

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml --fulltext entries --reindex-existing --verify
```

En un clúster, deja `fulltext = "entries"` hasta que todos los miembros
ejecuten esta versión, por la misma razón que la compresión.

Los índices vectoriales guardan sus listas de vecinos como números por
espacio, en la cuarta parte del espacio: los espacios nuevos y los
compactados lo usan, y el primero lleva el archivo al layout 22.
`--vector-links numbers` compacta en él los espacios que ya existen;
`[storage] vector_links = "ids"` sigue con el formato anterior, y esto
devuelve un archivo a su layout anterior (en un clúster, deja `ids` hasta
que todos los miembros ejecuten esta versión):

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml --vector-links ids --verify
```

Un servidor en marcha también compacta su archivo sin detenerse: `POST
/v1/storage/compact` (propietarios) lo compacta en el momento, y una
ventana de mantenimiento lo hace por su cuenta cuando se recuperaría
bastante. Una pasada retiene la base de datos un momento (menos de medio
segundo en un archivo de 272 MiB): las peticiones que llegan mientras tanto
la esperan, ninguna falla (en un archivo de varios GiB una pasada dura
más). Sin una sección `[maintenance]`, el servidor compacta cada noche entre
las 03:00 y las 05:00 UTC, juntando también las páginas que una carga
masiva deja medio llenas, cuando se recuperarían al menos 256 MiB y una
cuarta parte del archivo; una sección dada se toma tal cual (`compact =
"off"` lo desactiva).

```toml
[maintenance]
compact = "window"        # without a section: every night, pages packed
window = "03:00-05:00"    # UTC; it may run past midnight
min_free_mib = 256        # only when at least this much would come back
min_free_percent = 25     # and at least this share of the file
max_secs = 600            # no pass starts after this long
```

Cualquier ajuste también se cambia sin editar el archivo, con un comando o
con un script GQ:

```bash
grafeno config set maintenance.window 01:00-03:00
grafeno config set maintenance '{"compact": "off"}'
grafeno config get maintenance
grafeno config unset maintenance        # vuelve al valor por defecto
```

```text
SHOW SETTINGS;
ALTER SERVER SET maintenance.window = '01:00-03:00';
ALTER SERVER SET maintenance = {compact: 'window', window: '02:00-04:00', maximum: true};
ALTER SERVER RESET maintenance;
```

Ambos conservan los comentarios del archivo y rechazan un valor que el
servidor no aceptaría, dejando el archivo como estaba. Un servidor en
marcha toma el mantenimiento al instante; los demás ajustes, al
reiniciarse. `ALTER SERVER` es para propietarios; el token nunca se muestra
y se cambia con `grafeno config token --rotate`.

Un servidor en marcha también planifica y ejecuta migraciones en
`/v1/storage/migrations` (propietarios), a través de su escritor, entre las
demás escrituras. En un clúster, migra el archivo de cada miembro con su
servidor detenido, de uno en uno: la migración es física y no se replica.

Para llevar un namespace a otras herramientas o traerlo de ellas (hojas de
cálculo, programas de dibujo y análisis de grafos, otras bases de datos),
usa CSV o GraphML. Guardan el conocimiento actual, sin los hechos retractados
ni la historia detrás de ellos, así que no reemplazan un respaldo:

```bash
grafeno export --format csv -n notes -o notes-csv
```

```bash
grafeno import --format csv -n notes notes-csv/nodes.csv --edges notes-csv/edges.csv
```

```bash
grafeno export --format graphml -n notes -o notes.graphml
```

```bash
grafeno import --format graphml -n notes notes.graphml
```

Un namespace con hiperaristas exporta un tercer archivo CSV,
`hyperedges.csv` (los participantes de cada una en JSON en
`:PARTICIPANTS`), que se lee con `--hyperedges notes-csv/hyperedges.csv`;
GraphML las escribe como sus propios elementos `<hyperedge>`, y una
importación las lee de cualquier herramienta que los escriba.

## Configuración

`grafeno.toml` lo lee el servicio, y también `grafeno serve --config` y
`grafeno shell --config`. Reinicia el servicio después de cambiarlo.

```toml
db = "/var/lib/grafeno/grafeno.redb"
addr = "127.0.0.1:7810"     # "0.0.0.0:7810" listens on every network interface
token = "…"                 # every /v1 request needs `Authorization: Bearer <token>`
cors_origins = []           # origins allowed to call the API from a browser ("*": any)
durability = "immediate"    # or "eventual": faster writes, a crash loses at most 0.5 s
max_requests = 512          # served at once (a write waiting for the writer gives its turn back); more wait
queue_requests = 1024       # may wait at once; more get 503 with Retry-After: 1
queue_wait_ms = 5000        # how long one waits for a turn before 503
copy_before_upgrade = true  # copy the database before a new version upgrades its layout

[query]                     # limits for each GQ query over HTTP and MCP; 0 turns one off
timeout_secs = 30
max_reads = 50000000        # nodes, edges and index entries read
max_rows = 1000000          # rows held at once
max_memory_mb = 512         # one value a query builds, or the rows it holds at once
max_cost = 0                # refuse queries EXPLAIN estimates above this (0: off)
scan_threads = 0            # threads large read scans share, over every query (0: one per CPU; 1: off)

[writer]                    # the group commit (see "Monitoring" below)
max_batch = 512             # writes per transaction at most
queue = 4096                # writes that may wait; more get 503
flush_ms = 500              # with eventual durability, how often commits reach the disk
import_chunk = 2000         # records per transaction of an import with ?bulk=true

[memory]                    # caches, in MiB (see "Memory" below)
cache_mb = 256              # pages of the database file
projection_cache_mb = 256   # graphs kept for graph algorithms
vector_cache_mb = 128       # vectors decoded while inserting embeddings

[storage]
compression = "auto"        # compress values where it pays; "off" writes them as they are
fulltext = "postings"       # full-text indexes built from now on; "entries" as earlier releases
vector_links = "numbers"    # vector spaces made or compacted from now on; "ids" as earlier releases

[indexing]
mode = "automatic"          # of namespaces without one: automatic, manual or hybrid

[changes]                   # the change log that streams and webhooks follow
enabled = true
max_entries = 1000000       # per namespace; 0 for no limit
max_age_days = 7            # 0 for no limit

[events]                    # change events with values (off by default)
enabled = false             # true: CREATE EVENT SUBSCRIPTION works, and
                            # commits record the values subscriptions ask for

[auth]                      # accounts and sign-in
session_minutes = 15        # an access token's life (sessions renew it)
refresh_days = 30           # a session's life
lockout_attempts = 5        # failed sign-ins that lock an account for a while
address_attempts = 20       # failed sign-ins that refuse an address for a while
lockout_minutes = 15

[background]                # work that follows the change log
extract = ["notes"]         # link what new and changed texts mention
communities = ["notes"]     # keep community summaries fresh
communities_every_secs = 300
communities_min_changes = 50
compact_vectors_at = 0.5    # rebuild a vector graph once removals reach this share of its vectors (0: never)
compact_vectors_min = 1000  # leave smaller graphs alone
compact_vectors_max = 50000 # and larger ones: compacting holds the writer (see below)
compact_vectors_below_recall = 0  # also when sampled recall@10 falls below this (0: never measure)
compact_vectors_every_secs = 300
train_dictionaries_every_secs = 600  # train missing compression dictionaries (0: never)

[transactions]              # BEGIN … COMMIT across requests
idle_timeout_secs = 30      # rolled back after this long without a request
max_secs = 600              # rolled back at this age, busy or not
wait_secs = 5               # how long BEGIN waits for the writing one before it
max_open = 256
```

Los flags y las variables de entorno (`GRAFENO_DB`, `GRAFENO_ADDR`,
`GRAFENO_TOKEN`) tienen prioridad sobre el archivo. Expón el puerto más allá
de `127.0.0.1` solo detrás de TLS (un proxy inverso) y con un token.

### Grafos vectoriales

Cada búsqueda vectorial recorre un grafo (HNSW). Eliminar o reemplazar un
vector repara los enlaces de sus vecinos en lugar de elegirlos de nuevo,
así que tras muchas eliminaciones (deduplicación, fusiones, olvido,
consolidación) algunos vectores pueden quedar inalcanzables y las
búsquedas pueden empeorar. `GET /v1/{ns}/vectors/health` cuenta las
eliminaciones desde que se construyó cada grafo (el del propio namespace
y el de cada índice vectorial), y `grafeno check` las muestra;
`grafeno check --recall 100` mide el recall@10 contra la búsqueda exacta.

El servidor compacta (vuelve a construir) un grafo cuando sus
eliminaciones llegan a `compact_vectors_at` de sus vectores, y lo revisa
cada `compact_vectors_every_secs`; en un clúster lo hace el líder y los
miembros lo repiten. Compactar retiene al escritor más o menos lo que
tardaría insertar de nuevo cada vector (unos 6 s para 20 000 vectores de
128 dimensiones), mientras las búsquedas siguen usando el grafo anterior
hasta que confirma: los grafos de más de `compact_vectors_max` quedan
para un momento tranquilo (`grafeno compact -n NS`, o
`POST /v1/{ns}/compact?index=…`). Lo que hizo aparece en
`GET /v1/background`. En un clúster, actualiza todos los miembros antes
de que se compacten índices vectoriales: un miembro más antiguo que
repite la compactación de un índice vectorial lo reconstruye con la
similitud por defecto.

### Indexación

Un namespace indexa por sí mismo las propiedades de sus nodos según
aparecen: decide el primer valor de cada propiedad de una etiqueta (una
cadena de hasta 256 caracteres, un número o un booleano reciben un índice de
propiedad, que sirve igualdades, rangos y prefijos; una cadena más larga, un
índice de texto completo; listas, mapas y nulos, ninguno). Son índices
corrientes, `auto_Etiqueta_propiedad`, que `SHOW INDEXES` muestra con
`origin` `auto` y las lecturas que usaron cada uno (`uses`), y se eliminan
como cualquiera: uno eliminado no se vuelve a crear. Una etiqueta tiene como
mucho 32 índices automáticos.

El modo de un namespace sin uno propio es el del servidor:

```toml
[indexing]
mode = "automatic"   # o "manual": solo CREATE INDEX; o "hybrid"
```

Un namespace puede tener el suyo, con reglas (`hybrid`): gana una regla para
la propiedad de una etiqueta, luego una exclusión, luego una regla para la
propiedad en cualquier etiqueta y por último la decisión automática:

```bash
grafeno shell --config /etc/grafeno/grafeno.toml -c "ALTER NAMESPACE docs SET INDEXING {mode: 'hybrid', exclude: ['raw'], labels: {Doc: {properties: {title: ['exact', 'fulltext']}}}}"
```

(`CREATE NAMESPACE docs OPTIONS {indexing: {...}}` e `indexing` en
`POST`/`PATCH /v1/namespaces` hacen lo mismo.) Una escritura también puede
nombrar los índices que quiere: `"indexes": {"title": ["exact", "fulltext"]}`
en un nodo escrito por HTTP los declara como lo haría `CREATE INDEX`.

Cambiar el modo de un namespace no construye nada: las propiedades que ya
tiene se quedan como están, y solo las que no ha visto reciben índices. Los
namespaces creados por una versión anterior no tienen modo y siguen en
manual. Para ambos, la migración planifica y construye los índices que el
modo quiere para los datos que hay (`grafeno storage status` lista los
namespaces de versiones anteriores):

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml --indexing automatic
```

### Memoria

Las cachés de Grafeno son la memoria principal que conserva: páginas del
archivo de la base (`cache_mb`), grafos proyectados para algoritmos
(`projection_cache_mb`) y vectores decodificados al insertar
(`vector_cache_mb`). Todo lo demás es por petición y está acotado por los
límites de `[query]`. Con 10 millones de aristas un servidor se mantiene
cerca de 300 MiB con los valores por defecto; en una máquina de 512 MiB fija
`cache_mb = 128` y `projection_cache_mb = 64` (los algoritmos de grafos sobre
un grafo así construyen entonces su proyección, de unos 140 MiB, cada vez, y
pueden necesitar un `timeout_secs` mayor). Cargar muchos embeddings va cerca
del doble de rápido con `vector_cache_mb = 1024` y transacciones de escritura
grandes, si la memoria alcanza. Las cifras están en
[benchmarks](benchmarks.md).

### Monitorización

`GET /v1/metrics` responde en el formato de texto de Prometheus: las
peticiones y su tiempo, las consultas GQ, los límites que alcanzan, la cola
del escritor, los grupos, el tiempo de commit y la latencia de escritura por
carril. Necesita un secreto, como el resto de `/v1`; sirve una clave con
cualquier permiso:

```yaml
scrape_configs:
  - job_name: grafeno
    metrics_path: /v1/metrics
    authorization:
      credentials: gfk_…
    static_configs:
      - targets: ["127.0.0.1:7810"]
```

Vigila `grafeno_write_queue` y `grafeno_write_seconds`: una cola que se
mantiene alta indica que las escrituras llegan más rápido de lo que un
escritor las confirma (cerca de 11 000 escrituras pequeñas por segundo en
un SSD con durabilidad inmediata, más con `durability = "eventual"`). Las
escrituras que indexan un texto y un vector cuestan mucho más, y casi todo
es el grafo vectorial: unas 500 por segundo con 30 000 vectores de 128
dimensiones, unas 375 con 100 000 (ver
[benchmarks](benchmarks.md#writes-with-vectors-on-the-one-writer-cratesgrafenoexamplesvector_writesrs), en
inglés); las búsquedas no se ralentizan por ellas.
`grafeno_write_rejected_total` cuenta los 503 por encima del límite de la
cola. Carga las exportaciones grandes con `?bulk=true`: así van en tramos
entre las escrituras de los agentes en lugar de antes que ellas.

## Navegadores y Grafeno Studio

El motor no sirve ninguna interfaz (antes de Grafeno 15 tenía Studio en
`/studio/`; esa dirección ahora indica adónde se fue). Grafeno Studio,
instalado por su cuenta, se conecta a la dirección del motor con su token.
Una página web que llama a la API desde un navegador (Studio alojado en un
servidor web, una aplicación propia) necesita que su origen esté permitido:

```bash
grafeno serve --config grafeno.toml --cors-origin https://studio.example.com
```

Grafeno Desktop, la aplicación de escritorio, no necesita ningún origen
permitido (envía las peticiones por sí misma). Para abrir un archivo de base
usa el motor instalado aquí: inicia `grafeno serve --stop-with-stdin` para
ese archivo en un puerto local con un token propio, y el motor se detiene
cuando se cierra el archivo o la aplicación. Instala primero el motor; la
aplicación lo encuentra en el `PATH` o donde lo dejan estos instaladores (o
en `GRAFENO_BIN`).

## Versiones y releases

El motor y Grafeno Studio / Grafeno Desktop son dos productos con sus propias
versiones, registros de cambios y releases: los del motor se etiquetan
`v<version>` en este repositorio ([CHANGELOG.md](../CHANGELOG.md)), los de la
aplicación de escritorio `desktop-v<version>` en el suyo. Cada uno se instala
por su cuenta y no toca al otro: los paquetes del motor no traen nada
gráfico, los del escritorio ni un servicio ni un motor, e instalar,
actualizar o quitar cualquiera de los dos conserva el otro y los datos del
motor. La aplicación de escritorio indica con qué versiones del motor
funciona (por la versión de la API de `GET /v1/about`, hoy 1).

## Compilar los instaladores

| Archivos | Comando | Necesita |
| -------- | ------- | -------- |
| Linux `.tar.gz`, `.deb`, `.rpm`, x86_64 y aarch64 | `docker build -f packaging/linux/Dockerfile --output dist/linux .` | Docker |
| Imagen de contenedor, amd64 y arm64 (a partir de esos archivos) | `docker buildx build -f packaging/docker/Dockerfile --platform linux/amd64,linux/arm64 -t grafeno .` | Docker (buildx) |
| Los repositorios APT y DNF | `GRAFENO_GPG_KEY=<key id> packaging/repo/build-repo.sh dist/linux site https://grafenodb.github.io/grafeno` | GnuPG, rpm, createrepo_c, apt-utils |
| Instalador `.exe` de Windows | `cargo build --release -p grafeno-server`, luego `iscc /DAppVersion=0.6.2 packaging\windows\grafeno.iss` | Rust (MSVC), Inno Setup 6 |
| Manifiestos de winget | `python packaging/windows/winget/make-manifests.py 0.6.2 dist\grafeno-0.6.2-windows-x64-setup.exe <url> dist\winget` | Python |

Ni Node ni un toolkit gráfico: el motor se compila solo con Rust. El binario
de aarch64 se compila de forma cruzada con Zig (`cargo zigbuild`), y el
módulo de SELinux se compila en una etapa AlmaLinux del mismo Dockerfile. Los
paquetes de Linux también salen con nombres sin la versión
(`grafeno-linux-x86_64.rpm`, `grafeno-linux-amd64.deb`,
`grafeno-linux-aarch64.rpm`, `grafeno-linux-arm64.deb`), que el instalador de
una línea pide al último release. `packaging/windows/grafeno.ico` es el
icono del ejecutable, del instalador y de sus accesos:
`packaging/windows/make-icon.sh` lo genera (de 16 a 256 píxeles, con Docker)
a partir de `packaging/windows/grafeno-mark.svg`, la marca del sitio de
Grafeno.

`.github/workflows/release.yml` los compila todos cuando se sube un tag
`v*` y publica un release en GitHub; agrega los paquetes a los repositorios
de la rama `gh-pages` (servida por GitHub Pages). Lo que firma viene de los
secretos del repositorio, cada uno opcional:

| Secreto | Qué firma |
| ------- | --------- |
| `MINISIGN_SECRET_KEY` | cada archivo del release (un `.minisig` junto a cada uno); el instalador de una línea los comprueba con la clave pública |
| `GPG_PRIVATE_KEY` | los metadatos de los repositorios y los archivos `.rpm` que contienen |
| `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD` | `grafeno.exe`, el instalador y su desinstalador (Authenticode) |

Crear las claves, una sola vez: `minisign -G -W` (publica la clave pública,
y pon `MINISIGN_KEY` en `install.sh` con ella), y
`gpg --quick-gen-key "Grafeno releases" rsa4096 sign never` sin frase de
paso, exportada con `gpg --armor --export-secret-keys`. GitHub Pages debe
servir la rama `gh-pages`. Los manifiestos de winget vienen con cada release
(`grafeno-<version>-winget.zip`), para enviarlos a `microsoft/winget-pkgs`.

Cómo se prueban en máquinas limpias:

- `packaging/linux/test-install.sh [--repo] [--systemd] [--arm64] [imagen ...]`
  sirve `dist/linux` como un release, firmado con claves desechables, y
  ejecuta el instalador de una línea, como root y como usuario, en
  contenedores limpios (AlmaLinux 9 y 8, Rocky 9, Fedora 42, Debian 12,
  Ubuntu 24.04 por defecto): la suma de comprobación y la firma (una clave
  equivocada se rechaza), la versión, el usuario, la configuración, el
  servidor respondiendo con ella, `grafeno doctor`, nada gráfico instalado,
  y la purga del `.deb`. `--repo` construye los repositorios con una clave
  GnuPG desechable e instala desde ellos, con los gestores de paquetes
  comprobando las firmas. `--arm64` lo repite en aarch64 (emulado).
  `--systemd` arranca systemd en un contenedor AlmaLinux: el servicio corre
  y está habilitado; `grafeno setup` crea una segunda instancia con un
  administrador que inicia sesión, y otra con sus datos en otro lugar que
  luego se elimina con sus datos; una base antigua se copia antes de
  actualizar su formato y `grafeno instances rollback` la restaura; una
  actualización reinicia las instancias en marcha; quitar el paquete
  conserva los datos.
- `.github/workflows/installers.yml` ejecuta eso, instala el `.deb` en el
  propio runner de Ubuntu con su perfil de AppArmor aplicado (el servicio y
  una instancia con sus datos en otro lugar, confinados, funcionando y sin
  ninguna denegación), y en un runner de Windows instala el instalador en
  modo desatendido (su propia carpeta de datos y puerto, la cuenta virtual,
  un administrador que inicia sesión, eventos legibles en el Visor de
  eventos, `grafeno doctor`), actualiza encima (conservando la
  configuración y la cuenta), desinstala conservando los datos, instala
  sobre los datos conservados, y desinstala con `/PURGE=1`.
