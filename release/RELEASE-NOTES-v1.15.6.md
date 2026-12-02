# VictusFanControl 1.15.6 preliminar

- Automático conserva la confirmación de devolución de los ventiladores al firmware si falla una comprobación de cTGP. cTGP conserva su propio diagnóstico y Automático vuelve a comprobar la liberación y los sensores antes de reactivarse.
- Elegir Firmware cancela la reactivación pendiente. Si un reintento encuentra la aplicación ocupada antes de empezar, devuelve su turno para poder intentarlo más adelante.
- Una suspensión durante la lectura de registros de recuperación activa la liberación de la sesión y procesa la reanudación. Si la devolución anterior ya estaba confirmada, puedes volver a solicitar Automático al despertar.
- Desactivar CPU o GPU invalida las activaciones de ese dominio que siguen esperando el envío.
- Al cancelar el instalador, la base externa puede volver a conectarse con sus ajustes guardados cuando Windows está activo.

Versión preliminar para HP 8C40/F.18. Queda pendiente validar estos cambios durante la suspensión y reanudación físicas en el portátil.
