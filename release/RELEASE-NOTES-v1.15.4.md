# VictusFanControl 1.15.4 preliminar

Corrige el fallo de entrada a Automático cuando un rechazo de cTGP coincide con
una lectura de RPM en curso. La lectura de ventiladores continúa y el fallo se
mantiene en cTGP; una operación con finalización incierta conserva el bloqueo.
Se respeta la opción explícita de interrumpir Automático ante fallos de cTGP.

Por solicitud del usuario, cTGP deja de exigir el controlador NVIDIA 621.01.
Las versiones nuevas se admiten si NVML responde y se conservan las comprobaciones
del HP 8C40/F.18, DSDT, GPU/subsystem, VBIOS, máximo de 75 W y cargador HP de 200 W.
Siguen siendo obligatorias la política inicial, la confirmación de activación
y la restauración con doble lectura. No se cambian controladores ni firmware.

Incluye regresiones del arranque concurrente, rechazo local, compatibilidad de
versiones y suspensión, además de los controles de ciclo de vida existentes.
Los ensayos aislados no acreditan una suspensión física ni el funcionamiento
de cTGP con un controlador que todavía no está instalado en este portátil.
