# VictusFanControl 1.15.8 preliminar

- Corrige la espera indefinida de confirmación de CPU/GPU que podía impedir la vuelta de Automático tras reanudar Windows.
- Si falla el ajuste de CPU o GPU, el programa sigue intentando recuperar las demás funciones disponibles, incluido cTGP. Las comprobaciones de seguridad compartidas siguen vigentes.
- El registro indica por qué se espera la confirmación y cuándo termina la espera.
- Se ha probado la reanudación simulada. Queda pendiente verificar un ciclo real de suspensión y reanudación en el portátil.
