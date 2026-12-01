# VictusFanControl 1.15.3 preliminar

Corrige el bloqueo de Automático después de suspender o apagar la pantalla
cuando cTGP ya había rechazado su comprobación de compatibilidad.

- La confirmación de liberación de ventiladores se valida por separado de un
  error de cTGP inactivo y sin control adquirido. El fallo de cTGP sigue visible.
- Una liberación por dominio conserva su prueba exacta cuando termina después
  el supervisor compartido; no se repiten las órdenes de restauración.
- La reanudación puede confirmar una limpieza terminada después del primer
  fallo. Espera el proceso y los informes de esa sesión, agrupa notificaciones
  duplicadas y respeta una nueva suspensión mientras espera.
- La telemetría solo se reanuda tras confirmar la limpieza. Las operaciones
  nativas inciertas, recibos ajenos o incompletos mantienen el bloqueo.
- El diagnóstico de compatibilidad cTGP distingue controlador, VBIOS y máximo
  de potencia, conservando las condiciones de calificación existentes.

La regresión usa los componentes reales con supervisores simulados y comprueba
la conservación de las sesiones CPU/GPU. También se mantienen los casos de ciclo
de vida y las pruebas de interfaz de las notificaciones de energía en CI.
La validación de software no sustituye una nueva suspensión física del equipo.
Se conservan perfiles, conexión con la base externa y protecciones térmicas.
