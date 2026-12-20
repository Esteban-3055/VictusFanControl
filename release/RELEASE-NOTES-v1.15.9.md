# VictusFanControl 1.15.9 preliminar

- «Reiniciar sesión» vuelve a estar disponible tras un intento fallido de Automático. Si Windows interrumpe el reinicio, se puede volver a intentar al despertar.
- «Recuperar sesión definitiva» revisa y recupera los registros pendientes antes de abrir un proceso nuevo. La recuperación en segundo plano mantiene la ventana actual.
- Ambos reinicios manuales abren la aplicación en Firmware con Automático desactivado y conservan el perfil guardado, el borrador y la pestaña. Guarda o descarta antes los cambios de HyperX y de la base externa.
- El cierre admite la confirmación tardía del supervisor WMI de la misma sesión sin repetir órdenes. Si una operación nativa sigue sin confirmar, el reinicio permanece bloqueado.
- Se probaron procesos nuevos y suspensión simulada. Queda pendiente validar la recuperación ante una interrupción real.
