# VictusFanControl 1.15.5 preliminar

Mejora la recuperación independiente y corrige los once casos encontrados en la
auditoría de la versión 1.15.4.

- Un rechazo de cTGP por cargador o política inicial conserva Automático cuando
  no se ha adquirido ese control, aunque haya una lectura RPM concurrente.
- cTGP puede recuperarse en un supervisor compartido que sigue funcionando,
  sin esperar a que los ventiladores abandonen su control normal.
- Encender cTGP permite un nuevo intento después de agotar sus reintentos,
  siempre que exista una confirmación vigente de que está desactivado o liberado.
- Apagar una función retira su solicitud antes de esperar otras operaciones y
  cancela los reintentos pendientes. Una orden ya enviada conserva su seguimiento.
- Cambiar una función mientras Automático espera sensores conserva su solicitud
  de inicio. Ese inicio respeta las selecciones explícitas del usuario.
- Un fallo local de CPU o GPU permite continuar con la recuperación de los
  ventiladores y ajustar el otro componente sano, con identidad y registros
  de propiedad confirmados. Los fallos compartidos siguen bloqueando cambios.
- Las consultas periódicas pueden detectar un cambio de cargador para el
  componente sano cuando se pierde una notificación de Windows, sin reactivar
  el componente que ha fallado.
- Volver de pantalla apagada a atenuada también reanuda la telemetría.
- Los fallos persistentes del lector se reconocen por su estado real `Faulted`,
  incluso si alternan con intentos breves de recuperación.
- Suspender durante la comprobación inicial de una recuperación completa su
  ruta de liberación y conserva una reanudación que haya llegado mientras esperaba.

Las pruebas de software usan controles simulados, procesos de prueba y ventanas
invisibles. La publicación incluye instalador normal y paquete ZIP verificados.
La instalación en este PC y la comprobación física de suspensión/reanudación
quedan pendientes hasta que el usuario esté presente. No se han ampliado las
autorizaciones de hardware, cambiado firmware ni alterado protecciones térmicas.
