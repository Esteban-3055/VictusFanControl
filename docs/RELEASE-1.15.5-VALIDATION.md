# Validación de 1.15.5 preliminar

La auditoría sobre la publicación oficial 1.15.4 identificó once casos. Esta
entrega añade regresiones reproducibles y corrige su coordinación. Una prueba
de software no acredita una nueva cualificación física del portátil.

| Caso | Corrección | Regresión |
| --- | --- | --- |
| A1 | Cargador/política inicial rechazados antes del setter usan el tipo de rechazo sin adquisición. No se confunde la lectura RPM de otro propietario con un setter cTGP. | Clasificación de ambos rechazos, cero setters e intenciones; regresión existente del supervisor con lectura concurrente. |
| A2 | El reintento distingue un supervisor vivo de la necesidad de crear otro. | Reintento con supervisor compartido vivo y callback de creación bloqueado. |
| A3 | El editor no cancela Automático pendiente; el runtime conserva las selecciones explícitas durante el atajo de inicio. | Formulario invisible y entrada real de runtime con CPU apagada y GPU seleccionada. |
| A4 | La confirmación del propietario se separa de la salud de todos sus dominios. La política acoplada conserva su requisito de salud. | CPU/GPU fallida por separado; admisión de ventiladores independientes, identidades y registros intactos. |
| B1 | Encender renueva el presupuesto solo después de una confirmación segura de cTGP desactivado/liberado. | Tres intentos agotados y activación manual sin pasar por otro apagado. |
| B2 | Las solicitudes explícitas invalidan recuperaciones antes de esperar la cola común. | Apagar durante cola ocupada y reintento ya encolado; traza simulada ON/OFF sin una nueva adquisición. |
| B3 | STATUS consulta la fuente y mueve solo dominios sanos ante un fallo local. | Transición fallida conservada, cambio de fuente sin notificación y cero reenvíos al dominio fallido. |
| B4 | Pantalla atenuada es un retorno visible, sujeto a liberación confirmada. | Off/On y Off/Dimmed en formularios nunca mostrados. |
| C1 | El supervisor reconoce Faulted y conserva el episodio durante Recovering/Faulted. | Estado persistente y secuencia de recuperaciones breves. |
| C2 | La cancelación anterior al cierre conserva una tarea de liberación exacta y reconcilia la reanudación pendiente. | Suspensión/pantalla apagada durante lectura de inventario, con retorno antes y después de finalizarla. |
| C3 | El protocolo distingue fallos compartidos y por dominio. Cada actualización declara los dominios que cambia y solo admite los sanos. | Admisión CPU/GPU en ambos sentidos, actualización del supervisor y controles negativos de identidad/cierre/fallo compartido. |

## Límites preservados

- Los campos opcionales de aislamiento del protocolo requieren evidencia
  explícita del supervisor. Una respuesta anterior sin esa evidencia conserva
  el criterio conservador de salud global.
- La transferencia exige el mismo proceso, inicio, nonce, selección y registros
  de sesiones. Un error local no prueba una retirada ni permite otro propietario.
- La incertidumbre WMI, una identidad inválida, un fallo de fuente compartida y
  una liberación sin confirmar siguen cerrando la admisión correspondiente.
- Apagar impide trabajo aún no despachado; no declara cancelada una orden nativa
  que ya se haya enviado.
- Un error de fuente identificado por dominio inicia su propia recuperación
  aunque el estado de su controlador siga figurando como activo. Las pruebas
  verifican ambos sentidos sin marcar como fallido al componente sano.
- No se cambia el firmware ESP32, la calificación HP/NVIDIA, el control térmico
  ni los valores de perfiles del usuario.

## Verificación

`--isolation-audit-self-test` ejercita las regresiones de coordinación y energía
sin mostrar formularios ni iniciar lectores físicos. Se ejecuta antes de las
comprobaciones completas de CI y se incorpora a la publicación oficial.

Las regresiones existentes de recuperación local, controles independientes,
supervisión WMI, cierre de sesiones y actualizaciones CPU/GPU se vuelven a
comprobar. Los paquetes se publican solo después de las verificaciones del mismo
commit, incluidos firmware, red y manifiestos. El instalador se verifica sin
ejecutar una instalación en el PC del usuario.

La instalación y las pruebas físicas actuales de suspensión/reanudación quedan
pendientes por petición expresa del usuario. Su versión instalada sigue intacta.
