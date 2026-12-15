# Cuánto cuesta construir las cabeceras de una Function

En StarlingMonkey, `Headers.set` borraba el valor anterior y volvía a llamar a `append`. El adaptador convertía el nombre dos veces y perdía el valor que ya tenía si rechazaba el nuevo. Ahora valida el nombre y el valor antes de una sola escritura en el Map. El [algoritmo de Fetch](https://fetch.spec.whatwg.org/#dom-headers-set) también valida antes de sustituir.

La prueba común de los dos motores parte de dos valores de `X-A`. Intenta escribir un valor con un salto de línea, comprueba que todavía puede leer `a, b` y sustituye los dos valores usando un nombre que cuenta las llamadas a `toString`. El preparador de `9605d429` falló en las dos comprobaciones. StarlingMonkey con el cambio y deno_core pasaron el mismo caso.

Con ocho clientes y cuatro cabeceras extra, el caudal mediano de Konae pasó de 2.067 a 2.364 lecturas públicas por segundo y de 2.055 a 2.169 con sesión. En la respuesta sencilla la variación entre rondas impide atribuir una mejora al cambio.

## Qué medí

Ejecuté dos series en Docker Linux arm64. La primera añade cuatro cabeceras en el GET de `records.mjs`, justo después de llamar a la acción. La segunda conserva la respuesta de referencia.

```js
const rows = await c.env.actions.call(`${scope}.read`, {});
c.header("X-Record-Count", String(rows.length));
c.header("X-Data-Source", "records");
c.header("X-Record-Version", "1");
c.header("X-Result-Scope", scope);
return c.json(rows);
```

En cada serie, Konae y Next.js 16.4.6 usan el mismo handler con Hono 4.13.19 y TrieRouter. Next.js corre en producción con Node 26.0.0. Konae usa cuatro workers, cada uno con UID 10002. Cada variante usa los mismos binarios de Kernel y runner, con una base SQLite y una caché de compilación propias. Cambia el preparador de StarlingMonkey. Cada petición crea su propio Store y su propia instancia de Wasmtime.

El cliente mantiene ocho peticiones en vuelo contra una app. Alterna el orden de las lecturas públicas y las de 48 sesiones, rota los servidores e invierte el orden en rondas impares. Cada tanda descarta 48 calentamientos. El cliente exige un 401 sin sesión en la ruta privada, compara las 20 filas esperadas en cada éxito y verifica las cuatro cabeceras cuando corresponden.

## Cómo copia Hono las cabeceras

Cuando el handler llama a `c.header`, Hono guarda las cabeceras en una colección. Al crear la Response, el adaptador construía otra colección ordenando los nombres, recorriendo un generador y validando de nuevo cada par.

La variante `safe` copia los valores desde el Map privado cuando recibe una colección del propio adaptador con los métodos originales. Las subclases y los iteradores personalizados conservan la ruta pública. Cada copia tiene su propio Map y sus propios arrays. Las cookies se mantienen separadas.

El primer prototipo conservaba el espacio de más al copiar dos valores como `"a"` y `""`. La ruta anterior combinaba ambos valores y recortaba ese espacio. Descarté el prototipo. La variante revisada conserva esa normalización para los valores repetidos. En el componente con las cuatro cabeceras, Wasmtime copia 3.980.546 bytes de datos activos frente a los 3.974.820 de la referencia. Los dos cambios suman 5.726 bytes al estado inicial.

## Lecturas concurrentes

El [detalle por ronda](cabeceras.tsv) incluye 16 tandas de 1.600 lecturas por combinación de servidor, respuesta y acceso. En total son 409.600 lecturas medidas. La tabla muestra la mediana de las peticiones por segundo y el p95 de las 25.600 latencias de cada caso. `space` es la referencia, `direct` cambia solo `Headers.set` y `safe` incorpora también la copia. Next.js usa un proceso.

| Respuesta | Variante | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Cuatro campos extra | Referencia | 2.067 | 9,51 | 2.055 | 11,66 |
| Cuatro campos extra | Solo `set` | 2.290 | 7,51 | 2.060 | 6,88 |
| Cuatro campos extra | `set` y copia | 2.364 | 8,10 | 2.169 | 6,98 |
| Cuatro campos extra | Next.js | 4.077 | 5,50 | 3.742 | 9,27 |
| Sencilla | Referencia | 1.908 | 13,93 | 1.845 | 14,80 |
| Sencilla | Solo `set` | 1.785 | 11,35 | 1.811 | 12,52 |
| Sencilla | `set` y copia | 1.764 | 13,54 | 2.036 | 12,02 |
| Sencilla | Next.js | 2.786 | 7,93 | 3.274 | 9,36 |

Al comparar el caudal de cada variante con el de la referencia en la misma ronda, la mediana con cuatro campos extra subió un 10,8 % en públicas y un 4,4 % con sesión. La combinación ganó 11 y 12 de las 16 rondas, respectivamente. Frente a cambiar solo `set`, la copia aportó un 4,3 % y un 2,6 %, con 10 victorias en cada caso. El p95 público pasó de 7,51 ms con solo `set` a 8,10 ms al añadir la copia. El caudal mediano combinado alcanzó el 58 % del de Next.js en los dos tipos de lectura.

El tiempo de CPU de los cuatro workers por lectura pública con campos extra bajó de 1.450 a 1.244 µs. Con sesión pasó de 1.438 a 1.353 µs. Son medianas por tanda calculadas con los contadores de `/proc`, sin sumar la CPU del Kernel.

En la respuesta sencilla el resultado es incierto. La combinación ganó 10 de 16 rondas en los dos tipos de lectura. La mediana de la diferencia por ronda fue del +4,1 % en públicas y del +4,4 % con sesión. Al dividir las medianas de caudal, las públicas bajaron un 7,5 % y las privadas subieron un 10,3 %. La CPU de los workers en públicas subió de 1.403 a 1.438 µs. No hay evidencia suficiente para prometer una mejora en este caso.

La carga de la máquina cambió entre las dos series. Incluso en Next.js el caudal público pasó de 4.077 a 2.786 lecturas por segundo. Compara los servidores dentro de cada serie. Restar las dos series daría una estimación engañosa del coste de añadir cabeceras.

## Dónde cambia el tiempo

La sonda llama a la Function con una acción que devuelve 20 filas desde Rust. Verifica el estado 200 y los 2.841 bytes del cuerpo. Excluye HTTP, IPC y SQLite. Cada ronda descarta cinco ciclos y mide cien, con orden alterno y rotatorio. El [desglose de tiempos](cabeceras-motor.tsv) registra la mediana de los valores centrales superiores de 14 bloques. El ciclo incluye crear, ejecutar y destruir la instancia. Cada columna tiene su propia mediana.

En la serie `corrected`, comparé cada bloque con el de la referencia en su misma ronda. Con cuatro cabeceras extra, `direct` redujo el tiempo un 5,8 % en la mediana de las diferencias relativas y ganó 11 de 14 veces. Con la copia revisada, `safe` redujo el tiempo un 24,4 % y ganó las 14. En la respuesta sencilla las diferencias fueron del 0,1 % y del 0,5 %, con siete y ocho victorias. En este último caso, dividir las medianas de los tiempos da una impresión distinta de comparar los pares. La carga de la máquina varió durante las pruebas.

La sonda sencilla usa Hono 4.13.13 y la de cabeceras adicionales usa 4.13.19. Cada comparación usa su propio control. Descarté las tandas que coincidieron con compilaciones y una tanda bajo saturación donde la referencia superó los 6 ms por ciclo. Repetí esas pruebas en serie antes de empezar las lecturas HTTP.

### Qué otras opciones probé

- `warm` ejecuta operaciones sintéticas al preparar el módulo. Inicializar cabeceras redujo el tiempo en 9 de 14 rondas. Al mover esa inicialización al adaptador en `normal`, la mejora por pares quedó en el 0,9 % y el estado ganó 3.902 bytes. No compensa crear cabeceras ficticias en cada preparación.
- `values` prueba indexar caracteres en lugar de llamar a `charCodeAt`, guardar el primer valor como cadena y reconocer el tipo JSON. Ninguna variante mejoró la mediana por pares más del 1,1 %.
- `token` sustituye la tabla de caracteres válidos por una expresión regular. Con cuatro cabeceras extra ganó 13 de 14 rondas. En la respuesta sencilla ganó cuatro. La prueba HTTP conserva la validación original.
