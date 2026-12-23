app-name = AstraDrive

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = ,
account-removed = Cuenta { $email } desvinculada. Todo lo que hay en su Google Drive se conserva.
account-not-revoked = No se pudo revocar el acceso de AstraDrive a la cuenta de Google ({ $details }). Para revocarlo tú mismo, abre https://myaccount.google.com/permissions
account-added = Cuenta { $email } vinculada.
quota-used = { $used } de { $total } usados ({ $free } libres)
quota-used-unlimited = { $used } usados
auth-callback-success = Has iniciado sesión. Puedes cerrar esta pestaña y volver a AstraDrive.
auth-callback-failure = No se completó el inicio de sesión. Vuelve a AstraDrive e inténtalo de nuevo.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = Mi unidad
folder-shared-drives = Unidades compartidas
sync-conflict-copy = Cambió aquí y en Google Drive; tu versión se conservó como { $path }
sync-moved-to = «{ $name }» se guardó en { $folder }: su carpeta ya no está en Google Drive o es de solo lectura
notify-moved-title = «{ $name }» se guardó en { $folder }
notify-moved-body = Su carpeta se eliminó de Google Drive o ya no puedes escribir en ella.
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = copia en conflicto { $date }

status-up-to-date = Actualizado
status-checked-ago = { $minutes ->
    [0] comprobado ahora
    [one] comprobado hace 1 minuto
   *[other] comprobado hace { $minutes } minutos
}
status-starting = Iniciando…
status-offline = Sin conexión
status-offline-waiting = { $count ->
    [one] Sin conexión · 1 cambio se enviará al reconectar
   *[other] Sin conexión · { $count } cambios se enviarán al reconectar
}
status-uploading = { $count ->
    [one] Enviando 1 cambio…
   *[other] Enviando { $count } cambios…
}
status-problem = Problema con { $email }: { $message }

status-attention = Requiere tu atención
status-downloading = Descargando archivos sin conexión
status-left = faltan { $size }
status-download-failed = { $count ->
    [one] No se pudo descargar 1 archivo para usarlo sin conexión
   *[other] No se pudieron descargar { $count } archivos para usarlos sin conexión
}
notify-conflict-title = { $count ->
    [one] Un archivo cambió en dos lugares
   *[other] { $count } archivos cambiaron en dos lugares
}
notify-problem-title = No se pudo sincronizar { $email }
notify-mount-failed-title = No se pudo abrir la carpeta de Google Drive de { $email }
notify-upload-failed-title = Aún no se pudo subir «{ $name }»
notify-change-undone-title = Google Drive no aceptó un cambio en «{ $name }»; se deshizo
notify-background-title = AstraDrive sigue sincronizando
notify-background-body = Ábrelo de nuevo desde tus aplicaciones para verlo. Para dejar de sincronizar, elige Salir en su menú.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %d/%m/%Y %H:%M
trash-restored = “{ $name }” se restauró en { $location }.
trash-restored-unknown = “{ $name }” se restauró.
trash-location-unknown = una carpeta a la que ya no tienes acceso

stream-waiting = Esperando conexión para subir lo que se guardó aquí
stream-pending = { $count ->
    [one] 1 archivo guardado antes aún no estaba en Google Drive; subiéndolo.
   *[other] { $count } archivos guardados antes aún no estaban en Google Drive; subiéndolos.
}

offline-complete = { $total }, en este equipo
offline-progress = { $cached } de { $total } descargados
cache-usage = { $used } en uso, de los cuales { $offline } disponibles sin conexión. Límite: { $limit } (los archivos sin conexión no cuentan).
cache-cleared = Se liberaron { $freed }. Los archivos se descargan de nuevo al abrirlos.

## CLI

cli-about = Sincroniza tus cuentas de Google Drive con carpetas locales.
cli-heading-usage = Uso:
cli-heading-commands = Comandos
cli-heading-arguments = Argumentos
cli-heading-options = Opciones
cli-help = Mostrar ayuda
cli-version = Mostrar versión
cli-account-about = Administrar cuentas de Google vinculadas
cli-account-list-about = Listar cuentas vinculadas
cli-account-remove-about = Desvincular una cuenta (los archivos locales se conservan)
cli-account-remove-email = Correo de la cuenta a desvincular
cli-account-remove-force = Aunque haya archivos cambiados aquí que aún no estén en Google Drive (se quedan en este equipo y se suben si vuelves a añadir la cuenta)
cli-account-add-about = Vincular una cuenta de Google (abre el navegador para iniciar sesión)
cli-account-status-about = Mostrar el uso de almacenamiento de las cuentas vinculadas
cli-account-status-email = Solo esta cuenta (predeterminado: todas)
cli-account-add-open-url = Abre esta dirección en tu navegador para iniciar sesión:
cli-account-add-waiting = Esperando a que inicies sesión…
cli-account-add-stream = Todo su Google Drive aparece en { $path } (los archivos se descargan al abrirlos) mientras AstraDrive esté en ejecución: la aplicación o "astradrive daemon".
cli-account-list-empty = No hay cuentas vinculadas.
cli-config-about = Mostrar o cambiar la configuración
cli-config-show-about = Mostrar la configuración actual
cli-config-sync-root-about = Cambiar la carpeta que contiene las cuentas sincronizadas
cli-config-sync-root-path = Nueva carpeta de sincronización
cli-sync-about = Buscar cambios y subir ahora lo que está pendiente
cli-account-email = Correo de la cuenta
cli-settings-sync-root = Carpeta de sincronización: { $path }
cli-sync-root-changed = Carpeta de sincronización cambiada a { $path }.
cli-daemon-about = Mantener las cuentas sincronizadas en primer plano, sin interfaz gráfica
cli-daemon-started = AstraDrive está en ejecución y revisa Google Drive cada { $secs } segundos. Pulsa Ctrl+C para detenerlo.
cli-daemon-stopped = AstraDrive se detuvo.
cli-status-about = Mostrar qué está haciendo AstraDrive en segundo plano
cli-status-not-running = AstraDrive no se está ejecutando en segundo plano. Abre la aplicación o ejecuta "astradrive daemon".
cli-sync-requested = AstraDrive, en segundo plano, comprobará los cambios ahora.
cli-daemon-already-running = AstraDrive ya se está ejecutando en segundo plano (la aplicación en la bandeja del sistema u otro "astradrive daemon").
cli-trash-about = Ver y restaurar elementos de la papelera de Google Drive
cli-trash-list-about = Listar lo que hay en la papelera (se guarda 30 días)
cli-trash-restore-about = Devolver un elemento a donde estaba
cli-trash-item-id = Id del elemento, como lo muestra "trash list"
cli-trash-empty = La papelera está vacía.
cli-trash-entry = { $name }  (en { $location })  [{ $id }]
cli-offline-about = Conservar archivos y carpetas en este equipo, para usarlos sin internet
cli-offline-add-about = Hacer que un archivo o carpeta esté disponible sin conexión
cli-offline-remove-about = Dejar de conservar un archivo o carpeta sin conexión (sigue en Google Drive)
cli-offline-list-about = Listar lo que está disponible sin conexión
cli-offline-path = Ruta dentro de la carpeta de una cuenta, p. ej. ~/GoogleDrive/tu@gmail.com/Mi unidad/Docs
cli-offline-added = «{ $name }» se conservará en este equipo. Se descarga en segundo plano.
cli-offline-removed = «{ $name }» ya no se conserva sin conexión.
cli-offline-empty = No hay nada disponible sin conexión.
cli-offline-outside = { $path } no está dentro de la carpeta de una cuenta vinculada.
cli-cache-about = Gestiona el espacio que usan los archivos descargados
cli-cache-show-about = Muestra cuánto espacio usa la caché
cli-cache-clear-about = Elimina el contenido descargado, excepto lo disponible sin conexión (nada cambia en Google Drive)
cli-cache-limit-about = Define cuánto espacio puede usar la caché (los archivos sin conexión no cuentan)
cli-cache-size = Tamaño, p. ej. 5G o 500M
cli-cache-invalid-size = no es un tamaño: usa p. ej. 5G, 500M o 1,5G
cli-cache-limit-set = La caché ahora puede usar hasta { $limit }.

## GUI

gui-load-error-title = No se pudieron cargar las cuentas
gui-remove-account = Desvincular cuenta
gui-remove-confirm-title = ¿Desvincular { $email }?
gui-remove-confirm-body = La carpeta de su Drive desaparecerá de este equipo; todo lo que hay en Google Drive se conserva. En otros equipos donde uses AstraDrive con esta cuenta habrá que volver a iniciar sesión.
gui-cancel = Cancelar
gui-close = Cerrar
gui-remove = Desvincular
gui-add-account = Añadir cuenta
gui-add-waiting-title = Iniciar sesión con Google
gui-add-waiting-body = Continúa en tu navegador. Si no se abrió, usa el enlace de abajo.
gui-open-browser = Abrir página de inicio de sesión
gui-quota-loading = Comprobando almacenamiento…
gui-quota-error = No se pudo comprobar el almacenamiento
gui-main-menu = Menú principal
gui-preferences = Preferencias
gui-about = Acerca de AstraDrive
gui-quit = Salir
gui-about-comments = Tu Google Drive como una carpeta en Linux: los archivos se descargan al abrirlos, y los que elijas funcionan sin conexión.
gui-sync-group = Ubicación
gui-open-folder = Abrir carpeta
gui-sync-root = Carpeta de Drive
gui-sync-root-change = Cambiar…
gui-sync-root-note = Cada cuenta tiene su propia carpeta dentro de ella.
gui-background-group = Segundo plano
gui-autostart = Iniciar con la sesión
gui-autostart-subtitle = Funciona en la bandeja del sistema, sin abrir la ventana
gui-autostart-failed = No se pudo cambiar el inicio con la sesión: { $details }
gui-host-elsewhere = Otro proceso de AstraDrive (como "astradrive daemon") ya está sincronizando en segundo plano.
tray-open = Abrir AstraDrive
tray-sync-now = Sincronizar ahora
tray-quit = Salir
gui-notifications = Notificaciones
gui-notifications-subtitle = Avisarme de conflictos y problemas de sincronización
gui-trash = Papelera de Google Drive
gui-trash-subtitle = Restaurar elementos eliminados en los últimos 30 días
gui-trash-empty-title = La papelera está vacía
gui-trash-empty-description = Los elementos eliminados de Google Drive se quedan aquí 30 días.
gui-trash-restore = Restaurar
gui-trash-entry = En { $location }
gui-trash-entry-dated = En { $location } · eliminado el { $date }
gui-offline = Disponible sin conexión
gui-offline-description = Se conservan completos en este equipo y al día. Lo demás se descarga cuando lo abres.
gui-offline-empty = Aún no has elegido nada
gui-offline-add-file = Añadir archivo…
gui-offline-add-folder = Añadir carpeta…
gui-offline-remove = Dejar de conservar sin conexión
gui-cache-group = Espacio en este equipo
gui-cache-description = Los archivos que abres se guardan un tiempo, para que se abran más rápido la próxima vez.
gui-cache-usage = Espacio en Uso
gui-cache-calculating = Calculando…
gui-cache-limit = Límite
gui-cache-limit-subtitle = Por encima, se elimina el contenido más antiguo; los archivos sin conexión no cuentan
gui-cache-clear = Liberar espacio
gui-cache-clear-subtitle = Elimina las copias descargadas; los archivos sin conexión se conservan
gui-cache-clear-action = Vaciar
gui-cache-clear-title = ¿Vaciar la caché?
gui-cache-clear-body = El contenido descargado se elimina de este equipo, excepto los archivos disponibles sin conexión. Nada cambia en Google Drive; los archivos se descargan de nuevo al abrirlos.

gui-welcome-title = Tu Google Drive en una carpeta
gui-welcome-description = Explora, abre y guarda archivos como si estuvieran en este equipo. Elige qué queda disponible sin internet.
gui-welcome-action = Iniciar sesión con Google
gui-open-web = Abrir en la web
gui-account-menu = Menú de la cuenta
gui-about-built-on = Basado en
gui-offline-none = Elige qué conservar en este equipo
gui-offline-everything = Todo
gui-offline-count = { $count ->
    [one] 1 elemento
   *[other] { $count } elementos
}
gui-offline-all = Conservar toda Mi unidad sin conexión
gui-offline-all-subtitle = Los archivos nuevos se descargan en cuanto aparecen
gui-offline-all-on = Toda Mi unidad ya está incluida.
gui-offline-items = Archivos y carpetas

## Activity

gui-activity = Actividad
gui-activity-subtitle = Lo que se subió y cambió
activity-conflicts = { $count ->
    [one] 1 archivo cambió en dos lugares: elige qué conservar
   *[other] { $count } archivos cambiaron en dos lugares: elige qué conservar
}
activity-others = { $count ->
    [one] { $name } y 1 más
   *[other] { $name } y { $count } más
}
activity-added = Subido
activity-created = Creada
activity-edited = Cambios subidos
activity-renamed = Renombrado
activity-moved = Movido
activity-deleted = Movido a la papelera
activity-restored = Restaurado
activity-saved-elsewhere = Guardado aquí, porque su carpeta ya no existe o es de solo lectura
activity-refused = Cambio deshecho: { $details }
activity-drive-added = Añadido en Google Drive
activity-drive-edited = Cambiado en Google Drive
activity-drive-renamed = Renombrado en Google Drive
activity-drive-moved = Movido en Google Drive
activity-drive-deleted = Eliminado en Google Drive
activity-kept-mine = Cambió en dos lugares; conservaste la versión de este equipo
activity-kept-drives = Cambió en dos lugares; conservaste la versión de Google Drive
activity-kept-both = Cambió en dos lugares; conservaste ambas
activity-today = Hoy
activity-yesterday = Ayer
# strftime syntax, as date-format.
day-format = %d/%m/%Y
time-format = %H:%M
gui-activity-decide = Elige qué conservar
gui-activity-decide-subtitle = Cambió aquí y en Google Drive · { $date }
gui-activity-uploading = De camino a Google Drive
gui-activity-sent = { $sent } de { $size }
gui-activity-waiting = En espera · { $size }
gui-activity-failed = Aún no se pudo subir; se vuelve a intentar · { $size }
gui-activity-empty-title = Nada todavía
gui-activity-empty-description = Aquí aparecerán los archivos subidos desde este equipo y los cambios hechos en otros lugares.
gui-conflict-resolve = Elegir…
gui-conflict-title = Cambió en dos lugares
gui-conflict-body = “{ $name }” cambió en este equipo y también en Google Drive. Las dos versiones están a salvo.
gui-conflict-mine = Versión de este equipo
gui-conflict-drives = Versión de Google Drive
gui-conflict-version = { $date } · { $size }
gui-conflict-open = Abrir
gui-conflict-keep = Conservar esta
gui-conflict-both = Conservar ambas
gui-conflict-note = La versión que no conserves sigue en Google Drive durante 30 días: en la papelera o en el historial de versiones del archivo.
gui-conflict-read-only = No puedes cambiar este archivo, así que tu versión se queda como copia.
gui-conflict-done = “{ $name }”: listo.
cli-activity-about = Mostrar lo que se subió y cambió hace poco, y los archivos que cambiaron en dos lugares
cli-activity-resolve-about = Elegir qué versión conservar de un archivo que cambió en dos lugares
cli-activity-id = Su número, como lo muestra "activity show"
cli-activity-show-about = Listarlos, de los más recientes a los más antiguos
cli-activity-keep = mine (la versión de este equipo), drive (la de Google Drive) o both (ambas)
cli-activity-empty = Nada todavía.
cli-activity-unknown = No hay ningún archivo así por decidir: { $id }
cli-activity-conflict = [{ $id }] { $name }  cambió aquí ({ $mine }) y en Google Drive ({ $drives })
error-changed-again = El archivo acaba de cambiar otra vez. Mira de nuevo las dos versiones y elige.

## Errors

error-account-not-found = No hay ninguna cuenta con el correo { $email }.
error-invalid-email = Dirección de correo no válida: { $email }
error-storage = No se pudo acceder a los datos almacenados: { $details }
error-no-config-dir = No se pudo determinar el directorio de configuración (¿está definido $HOME?).
error-missing-credentials = No hay credenciales guardadas para { $email }. Vuelve a añadir la cuenta.
error-sign-in-expired = Google pide que { $email } vuelva a iniciar sesión: agrega la cuenta de nuevo en AstraDrive. No se pierde nada de lo que espera subirse.
error-auth = Error al iniciar sesión: { $details }
error-credentials = No se pudo acceder al llavero del sistema: { $details }
error-drive = Falló la solicitud a Google Drive: { $details }
error-oauth-client-missing = El cliente OAuth de Google no está configurado. Guarda el archivo JSON descargado de Google Cloud Console como { $path }, o define { $id_var } y { $secret_var }.
error-oauth-client-unreadable = No se pudo leer el archivo del cliente OAuth { $path }: { $details }
error-invalid-sync-root = La carpeta de sincronización debe ser una ruta absoluta: { $path }
error-dbus = No se pudo usar el bus de la sesión (D-Bus): { $details }
error-mount = No se pudo mostrar Google Drive en { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 cambio hecho aquí aún no está en Google Drive. Vuelve a intentarlo cuando se haya enviado.
   *[other] { $count } cambios hechos aquí aún no están en Google Drive. Vuelve a intentarlo cuando se hayan enviado.
}
error-mount-not-empty = La carpeta { $path } no está vacía, así que Google Drive no se puede mostrar allí. Mueve su contenido a otro lugar.
