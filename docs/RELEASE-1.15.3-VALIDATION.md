# Validación de 1.15.3 preliminar

## Caso observado

En la 1.15.2, el evento Kernel-Power 506 del 1 de diciembre de 2026 a las
14:27:34 UTC coincidió con Display Off. El supervisor emitió un recibo de
ventiladores con liberación, retorno por defecto y finalización nativa aceptados.
cTGP conservaba un rechazo previo de compatibilidad, sin actividad ni propiedad.
El cliente rechazó el recibo por ese rechazo y la tarea de liberación quedó
fallida; los posteriores eventos 507 no reanudaban la telemetría. El informe
posterior acreditó limpieza y retirada de la concesión.

El defecto se reprodujo con los ensamblados instalados de la 1.15.2, un supervisor
en modo explícito de prueba, archivos propios y cero órdenes físicas.

## Comprobaciones nuevas

`--suspend-recovery-self-test` cubre:

- Rechazo de cTGP no adquirido junto a liberación válida de ventiladores.
- Rechazo de recibos ajenos, antiguos, futuros, incompletos o con incertidumbre.
- Composición de recibo por dominio y cierre final del mismo proceso y sesión.
- Cierre tardío que espera el retorno real de la operación y del proceso.
- Agrupación de notificaciones duplicadas y espera limitada entre comprobaciones.
- Conservación de intención y sesiones CPU/GPU durante limpieza y reanudación.

La suite de interfaz existente en CI añade cuatro casos con el Form de producción:
confirmación tardía, incertidumbre persistente, una nueva frontera Display Off
que llega mientras se espera y una limpieza que termina después de la espera
inicial y se confirma sin exigir otro ciclo de suspensión. Los límites de tiempo no acreditan limpieza por sí
solos y los recibos no autorizan una nueva adquisición de cTGP.

También se ejecutan las regresiones existentes: funciones independientes,
rendimiento, vida de sesiones, coordinación, telemetría, editor de reglas,
HyperX y 74 resultados de ciclo de vida con 1816 mutaciones de perfiles.

## Entrega y límites

La compilación, las pruebas de software, CI, integridad del paquete e instalación
se verifican por separado. No se afirma que este parche haya superado todavía
una suspensión/reanudación física en el portátil del usuario. La calificación
de cTGP no se amplía a otro controlador ni firmware; el motivo del rechazo se
informa con mayor precisión. No se cambia firmware ni se desactivan protecciones.
