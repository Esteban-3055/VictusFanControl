# VictusFanControl 1.15.7 preliminar

- Recuperación independiente de cTGP tras la devolución de ventiladores al firmware, con doble confirmación del valor inicial y respeto de la solicitud vigente.
- Registro de la política observada para diagnosticar cambios de cTGP.
- Pausa adaptativa de telemetría para reducir interrupciones después de operaciones lentas. Se mantiene el límite de seguridad de cinco segundos.
- Diagnósticos de fases de adquisición, procesamiento y publicación.
- Pruebas simuladas de recuperación, suspensión y desactivación manual. Validación física prolongada pendiente.