# Validación de 1.15.4 preliminar

## Incidente real

El 1 de diciembre a las 14:45:33 (America/Santiago), la versión oficial 1.15.3
rechazó cTGP por el controlador NVIDIA 621.40. La calificación no había enviado
órdenes HP ni adquirido cTGP. Una consulta RPM del proceso principal había
comenzado a las 14:45:33.554; su marcador compartido hizo que el rechazo se
clasificara como fallo de supervisión global. El supervisor cerró sin controles
adquiridos y las posteriores consultas quedaron bloqueadas por stop.signal.
La aplicación permanecía abierta, pero Automático no se activaba.

La configuración sin reglas explícitas ya contenía aislamiento de fallos. El
problema no requería cambiar las preferencias del usuario.

## Regresiones

- Reproducción negativa con el código 1.15.3 y un marcador RPM concurrente:
  el supervisor terminaba ante un rechazo previo a cualquier orden cTGP.
- El rechazo de calificación tiene tipo y clasificación propios antes de toda
  orden HP de cTGP. Una consulta RPM en curso puede terminar normalmente.
- El cliente conserva esa clasificación desde la respuesta del comando exacto.
  El runtime real mantiene Automático y la intención cTGP si su política permite
  aislar fallos. La política de interrupción explícita sigue aplicándose.
- Una finalización incierta o una sesión cerrada siguen impidiendo continuar.
- La eliminación de la lista de versiones admite 621.01, 621.40, 621.47 y una
  versión futura de prueba, conservando VBIOS, potencia e identidad NVML.
- Las pruebas de supervisores y rendimiento usan exclusivamente entradas
  fixture, procesos simulados y directorios propios; no escriben hardware.
- La comprobación de compatibilidad real, únicamente de lectura, pasó en este
  portátil con NVIDIA 621.40 después de retirar la lista de versiones. Se invocó
  exclusivamente `Hp8C40CtgpQualification.Verify`; no se activó cTGP en ese ensayo.

## Límites

El usuario autorizó retirar únicamente la restricción por número de controlador.
La identidad del portátil, firmware auditado, VBIOS, máximo de potencia, cargador,
confirmación HP y restauración no se amplían. No se instala el driver 621.47.
La validación de software, el paquete, la instalación y la observación del
equipo se registran separadamente; no se afirma una nueva prueba física de
suspensión y reanudación por estos ensayos.
