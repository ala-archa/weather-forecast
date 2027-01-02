# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Состояние проекта

Почасовая карта погоды на 72 ч для участка Ала-Арчи (7×7 км, сетка 235×235 по 30 м) вокруг хижины Рацека. Продукт пишется на Rust с нуля. ТЗ 1.0 лежит в `doc/ala-archa-rust-spec-v1.0/` (ниже `$SPEC`), дополнение 1.2 по температуре — в `doc/ala-archa-spec-v1.2-temperature-addendum/` (ниже `$ADDENDUM`), дополнение 1.3.1 по погоде на время выхода — в `doc/ala-archa-spec-v1.3.1-weather-windows/` (ниже `$WINDOWS`). Готовность шагов смотреть в `PLAN.md`: описанное в ТЗ, включая цели `make lab-*`, может быть ещё не реализовано.

Принятые решения:

- `doc/` — неизменный эталон, закоммичен целиком. Рабочие копии `contracts/`, `config/`, `PLAN.md`, `STEPS.md` и `WINDOWS.md` живут в корне, правки и отметки вносятся только в них.
- Отступления от ТЗ и открытые вопросы записываются в `SPEC-CHANGES.md`. Приоритет: `SPEC-CHANGES.md`, затем `$WINDOWS` и `$ADDENDUM`, каждое в своей области, затем `$SPEC`.
- Сборка и тесты запускаются на сборочном сервере через `rb`, см. ниже. Локально — только если сервер недоступен (код 75), об этом сообщать.

Работа идёт по `PLAN.md`: 67 шагов с зависимостями и критериями приёмки. Чекбокс отмечается только при наличии изменения, автоматической проверки и зафиксированного результата (`reports/NN.md`).

Дополнение добавляет к шагам 39 подпунктов в `STEPS.md` (`04a`, `46b`…). Перед шагом проверять, нет ли у него подпункта: `make plan-status`.

Дополнение 1.3.1 добавляет 34 задачи `W01`–`W34` в `WINDOWS.md`. Они не задерживают шаги `PLAN.md` и `STEPS.md`. Первыми делать P0: эти входы потом не восстановить.

## Сборка через rb

- Любую команду сборки и проверки начинать с `rb`: `rb cargo clippy`, `rb make check`.
- Полный набор проверок — `rb sh tools/check-all.sh`. Он сам запускает всё параллельно, поэтому это одна команда, а не несколько `rb` рядом. `make check` в нём отдельно не идёт: `check-offline` — то же самое без сети. Журналы остаются на сервере в `target/checks`, забирать через `rb fetch`. Там же отчёт по A01–A16, T01–T16 и J01–J21: `acceptance.xml` (JUnit) и `acceptance.md`. При переименовании теста поправить его имя в `tools/acceptance.py`, иначе сценарий не пройдёт.
- Перед каждым коммитом и полным прогоном выполнять `cargo fmt --all`, также после слияния веток и мелких правок в тестах. Это единственная команда cargo, которую запускать локально, без `rb`: она ничего не собирает, а `rb cargo fmt` правит файлы на сервере и обратно их не возвращает. `check-all.sh` проверяет форматирование первым и при ошибке сразу останавливается.
- Порчи кода для отрицательного контроля передаются тому же скрипту аргументом, формат описан в `tools/breakages.py`. Непойманная порча даёт ошибку.
- Синхронизируется только то, что видит git. Файлы из `target/` и `var/` на сервер не попадают.
- Правки во время прогона безопасны: следующая команда `rb` в той же копии ждёт, пока он закончится. Но файл, изменённый до конца прошлой сборки, cargo может счесть собранным: перед следующим запуском сделать ему `touch`. Отдельный git worktree получает на сервере свою копию и кеш сборки.
- Полные прогоны и порчи запускать через очередь: `sh tools/turn.sh shared rb sh tools/check-all.sh …`, она общая для всех worktree и пускает по одной: две сразу перегружают сервер, на котором работает и прод долины. Замеры скорости — `sh tools/turn.sh alone …`, рядом с ними ничего не идёт. Clippy и отдельные тесты — `sh tools/turn.sh short rb …`, они ждут только замеров. Остановленный прогон доживает на сервере и портит следующий, поэтому начатый не обрывать.
- Новый worktree сервер заполняет копией сборки больше часа, поэтому для следующей задачи брать освободившийся, а не создавать новый.
- Порча с итогом `RAN OUT OF TIME` не засчитана: повторить её отдельно, когда сервер свободен.
- Образ описан в `tools/rb.Dockerfile`. Новая системная программа или библиотека добавляется туда.

## Параллельная работа

- По возможности отдавать независимую работу агентам: шаги плана без взаимных зависимостей, ревью, подготовку данных. Мелочь на несколько вызовов делать самому.
- Агент, который меняет код, работает в отдельном git worktree от свежего `main`, и собирает через `rb` из этого worktree. Число одновременных сборок делит между собой сам `rb`.
- `PLAN.md`, `STEPS.md`, `WINDOWS.md`, `SPEC-CHANGES.md`, `CLAUDE.md` и коммиты в `main` ведёт только основная сессия. Агент возвращает для них готовый текст.
- Результат агента перед слиянием проверяется по коду и полным прогоном проверок, а не по его отчёту.

## Коммиты и версии

- Conventional Commits: `type(scope): summary`, scope необязателен. Текст на английском, с минимумом markdown.
- Версии по SemVer, согласованно с типами коммитов: `fix` — patch, `feat` — minor, `!` или `BREAKING CHANGE` — major. Версия общая для workspace, в `Cargo.toml`.

## Команды

Из корня, сборка и проверки через `rb`:

```sh
rb sh tools/check-all.sh  # всё перечисленное ниже до plan-status, параллельно
make check          # fmt, clippy, тесты
make check-offline  # то же без доступа к сети
make check-page CHROME=chromium  # страница карты в настоящем Chrome, с вкладкой выходов и без неё, и на стенде с обрывом связи, нужен Node
make page-stand CHROME=chromium  # только сценарий на стенде
make spec-check     # целостность ТЗ и дополнений, эталонные расчёты, нужен Node
make basemap OSM=<ответ Overpass>  # заново подготовить подложку карты, нужен Python с GDAL и numpy, см. crates/edge/web/terrain/README.md
python3 -B tools/area.py <project.yaml> <каталог>  # рельеф и лёд другого участка из cop_all.tif и rgi_all.geojson в этом каталоге
make geo-check      # эталонная подготовка растров, нужен Python с GDAL и numpy
make plan-status    # какие задачи PLAN.md, STEPS.md и WINDOWS.md доступны
make lab-prepare    # проверка машины, тестовый PKI, каталоги; один раз и раз в сутки
make lab-test       # чтение всех фикстур без сети
make lab-chaos CHROME=chromium  # сценарии A01–A16 без сети, отчёт target/checks/acceptance.xml и .md
make lab-up         # оба узла и карта в изолированной сети, состояние в var/lab. Карта пуста до первого advance на час, дальше выпуски считаются сами
make lab-status     # и lab-down: остановка с сохранением состояния
cargo run -p lab -- advance config 3600  # сдвинуть время стенда на час
cargo run -p lab -- link config down     # разорвать связь между узлами, up — восстановить
cargo run -p lab -- valley config off    # выключить только сервер долины, on — включить
# Поставить выпуск в очередь долины на остановленном стенде, дальше он доставится сам. Номер должен быть больше уже посчитанных
cargo run -p valley -- import --lab config/weather-forecast-lab.yaml config/weather-forecast-project.yaml config/weather-forecast-valley.yaml <каталог с manifest.json>
# Синтетический выпуск на всю сетку в новый каталог
cargo run -p lab -- release config <новый каталог>
# То же прямо на узел хижины, без доставки
cargo run -p edge -- import --lab config/weather-forecast-lab.yaml config/weather-forecast-project.yaml config/weather-forecast-edge.yaml <каталог с manifest.json>
# Загрузить один запуск GFS в каталог, сервер должен быть остановлен. Идёт в сеть, около 2 ГБ, повтор докачивает недостающее
cargo run --release -p valley -- fetch config/weather-forecast-project.yaml config/weather-forecast-valley.yaml gfs025 2026-12-31T00:00:00Z
# Другие источники: ifs025 (IFS 0,25°, около 0,5 ГБ), icon13 (ICON, около 2,5 ГБ), ifs_o1280 (IFS 9 км через Open-Meteo, 75–90 кБ)
# Ансамбли, только запуски 00 и 12 UTC: gefs025 (около 3,4 ГБ, полчаса), ifs_ens025 (около 4,7 ГБ, больше получаса, сначала загрузить ifs025 того же запуска). Для сравнения aifs025 (AIFS Single)
# Опросить станции и догрузить пропущенное: isoc (ISOC) или wis2 (сводки Кыргызгидромета). Сервер должен быть остановлен. С двумя временами UTC загружается это окно
cargo run --release -p valley -- fetch config/weather-forecast-project.yaml config/weather-forecast-valley.yaml isoc|wis2 [<from> <to>]
# Загрузить снимки снега Sentinel-2, снятые с указанного момента. Сервер должен быть остановлен, около 0,1 МБ на снимок
cargo run --release -p valley -- fetch config/weather-forecast-project.yaml config/weather-forecast-valley.yaml sentinel2 2026-12-20T00:00:00Z
# Облачность и снег VIIRS (NOAA-20 и NOAA-21) с указанного момента, для диагностики. Сервер должен быть остановлен, около 0,2 ГБ на пролёт, 3–4 пролёта в сутки у каждого
cargo run --release -p valley -- fetch config/weather-forecast-project.yaml config/weather-forecast-valley.yaml viirs 2026-12-30T00:00:00Z
# Рассчитать выпуск на всю сетку по загруженным полям в новый каталог, сервер должен быть остановлен. Ничего не публикует
cargo run --release -p valley -- forecast config/weather-forecast-project.yaml config/weather-forecast-valley.yaml geo/data 2026-12-31T06:00:00Z <новый каталог>
# Сравнить прогнозы хижины из журнала с измерениями: первая и последняя отсечка, на какой закрытый час известны измерения, новый каталог. simulated — с допущенными задержками моделей. operational пишет ещё stations.csv, neighbours.csv, station_outages.csv и transfer.csv. Сервер лучше остановить
cargo run --release -p valley -- replay config/weather-forecast-project.yaml config/weather-forecast-valley.yaml operational|simulated <from> <to> <as_of> <новый каталог>
# Обучить поправку температуры по журналу и сохранить её в реестр: состав прогноза, первая отсечка, конец обучения. На прогноз не влияет. Сервер остановить
cargo run --release -p valley -- train config/weather-forecast-project.yaml config/weather-forecast-valley.yaml <состав> <from> <until>
# Отчёт по журналу выходов: первый и последний вечер, на какой закрытый час известны измерения, новый каталог. Только читает. Сервер лучше остановить
cargo run --release -p valley -- outings config/weather-forecast-project.yaml config/weather-forecast-valley.yaml config/weather-forecast-window-eval.yaml <from> <to> <as_of> <новый каталог>
# Калибровка осадков для выходов: записать испытание до его начала, а после конца посчитать. В работу ничего не включает. Сервер остановить
cargo run --release -p valley -- rain-trial config/weather-forecast-project.yaml config/weather-forecast-valley.yaml config/weather-forecast-window-eval.yaml register <имя> <D> <часов> <первый вечер> <последний> <первый вечер проверки> <последний> <новый файл>
cargo run --release -p valley -- rain-trial config/weather-forecast-project.yaml config/weather-forecast-valley.yaml config/weather-forecast-window-eval.yaml run <файл> <новый каталог>
# Архив узла для установки (edge — aarch64-unknown-linux-gnu, valley — x86_64-unknown-linux-gnu), инструкция в deploy/README.md. Вторая команда проверяет сборку, установку, откат и смену CA
rb sh tools/package.sh edge aarch64-unknown-linux-gnu "$(git describe --always --dirty)" <новый каталог>
sh tools/turn.sh shared rb sh tools/release-check.sh target/checks/<новый каталог>
# Пакет Debian для хижины из распакованного архива. Тег vX.Y.Z собирает и публикует его сам, .github/workflows/release.yml
rb sh tools/deb.sh <распакованный архив> <каталог>
# Замеры шага 64: сначала prepare, потом hours, evenings, map или delivery <профиль>
sh tools/turn.sh alone rb python3 -B tools/perf.py prepare
# Сценарии стенда с включёнными тенями T1 и W1
rb sh -c 'cargo build --workspace && LAB_SHADOW=1 cargo test -p lab --test stand'
# T18 и J23: базы обоих узлов на следующей сборке и обратно, с SIGKILL, узлы разных версий и вкладка выходов. В check-all не входит, около 12 минут. Необязательные аргументы: <коммит старой сборки> <имя теста>. Старым может быть любой коммит, например v0.8.0: ключи и пределы берутся из его настроек. Новый ключ в шаблонах config/ добавлять в NEW_KEYS в crates/lab/tests/stand/rollback.rs
sh tools/turn.sh shared rb sh tools/rollback-check.sh
# Показать выбранную модель, вернуть предыдущую, выбрать по SHA-256 или сравнить с её простым контролем на данных после обучения
cargo run --release -p valley -- model config/weather-forecast-project.yaml config/weather-forecast-valley.yaml show|back|choose <sha256>|judge <sha256> <until>
# Карта на 127.0.0.1:9080, на стенде запускается сама третьим процессом (GET /map/v1/status)
cargo run -p edge -- map --lab config/weather-forecast-lab.yaml config/weather-forecast-project.yaml config/weather-forecast-edge.yaml
# Вкладка «На время выхода» включается ключом map.departures в weather-forecast-edge.yaml
# Сервер долины без стенда. Нужны файлы terrain.geodata_dir, сертификаты и mode: shadow. Источники включаются в разделе sources, по умолчанию выключены все
cargo run --release -p valley -- run config/weather-forecast-project.yaml config/weather-forecast-valley.yaml
# Снова обращаться к хосту после 401/403, сервер остановлен
cargo run --release -p valley -- allow config/weather-forecast-project.yaml config/weather-forecast-valley.yaml data.ecmwf.int
# Узел хижины и карта без стенда, два отдельных процесса. Узлу нужны сертификаты, обоим — mode: shadow
cargo run --release -p edge -- run config/weather-forecast-project.yaml config/weather-forecast-edge.yaml
cargo run --release -p edge -- map config/weather-forecast-project.yaml config/weather-forecast-edge.yaml
# Проверка файлов рельефа, геоида и ледников
cargo run -p valley -- check-geodata config/weather-forecast-project.yaml config/weather-forecast-valley.yaml geo/data
# Рельеф HMA над EGM2008 с маской качества, листы скачаны заранее, последний каталог не должен существовать
cargo run --release -p valley -- prepare-terrain config/weather-forecast-project.yaml config/weather-forecast-valley.yaml geo/data var/raw-hma var/terrain-hma
# Проверка конфигурации узла, для edge аналогично
cargo run -p valley -- check-config config/weather-forecast-project.yaml config/weather-forecast-valley.yaml
cargo test --locked -p valley --test cli version_reports_package_schema  # один тест
```

Эталонный комплект, из `$SPEC`:

```sh
# Все проверки эталонного стенда: cargo test + генерация пакета и модель сбойной доставки
sh lab/run.sh
# Один тест
cargo test --offline --locked --manifest-path lab/Cargo.toml levels
# Синтетический выпуск (каталог назначения не должен существовать)
cargo run --offline --locked --release --manifest-path lab/Cargo.toml -- geo/data <NEW_DIR>
# Целостность исходного комплекта
sha256sum -c SHA256SUMS --quiet
# Полная проверка схем, OpenAPI, фикстур и плана (нужны PyYAML, numpy, jsonschema, openapi-spec-validator)
python3 -B lab/verify_bundle.py
# Геоданные (нужны osgeo.gdal и numpy)
(cd geo && PROJ_NETWORK=OFF python3 -B selftest_geo.py)
# Тестовый CA и сертификаты на 2 дня
sh lab/make-test-pki.sh <NEW_DIR>
```

- В ТЗ указан `/usr/bin/python3`; на машине с Guix его нет, использовать `python3` из PATH.
- Чтобы не создавать `target/` внутри комплекта, задавать `CARGO_TARGET_DIR` вне `$SPEC`.
- Размер и хеши `.zst` зависят от версии Zstd. Пакеты разных сборок сравнивать по распакованным байтам.

## Где искать

| Вопрос | Документ в `$SPEC` |
|---|---|
| Узлы, модули Rust, время, снимок, хранение, лимиты | `docs/01-system.md` |
| Алгоритм baseline-1: отбор, профили, осадки, ансамбли, снег | `docs/02-forecast.md` |
| mTLS, формат пакета, транзакция публикации, журнал, UI | `docs/03-delivery.md` |
| Целевой стенд, отказы A01–A16, научная проверка, выкат | `docs/04-test-release.md` |
| Загрузка моделей, GRIB2, единицы, бюджет трафика | `nwp/NWP.md`, `nwp/sources.yaml`, `nwp/fixtures/README.md` |
| Датчик, камера, ISOC, WIS2, спутники, QC | `inputs/OBSERVATIONS.md`, `inputs/catalog.yaml` |
| DEM, геоид, ледники, домены | `geo/GEO.md`, `geo/candidates.yaml` |
| Правила YAML и что настроить перед установкой | `config/README.md` |

| Вопрос | Документ в `$ADDENDUM` |
|---|---|
| Видимость ревизий, QC, часовая метка, своевременность, записи каталога | `DATA.md` |
| Варианты высотной коррекции, смеси Trio/TrioAI, медианные поправки, ISOC | `TEMPERATURE.md` |
| Сценарии T01–T18, отчёт, допуск кандидата | `ACCEPTANCE.md` |
| Спутники, S01–S04 | `SOURCES.md` |
| Что перепроверить в уже сделанном | `REVIEW.md` |

| Вопрос | Документ в `$WINDOWS` |
|---|---|
| Ключи, снимок на 12:00 UTC, события и время фиксации, хранение | `DATA.md` |
| Вкладка «На время выхода», в ТЗ «По времени выхода» | `CLIENT.md`, пример в `client/` |
| События ветра, холода и осадков, поправка T21, выбор даты | `ALGORITHM.md`, эталон в `kernel/` |
| IFS ENS, Адыгене, станция 38486, проверка профилей, снег | `SOURCES.md` |
| Отчёт и решение | `EVALUATION.md` |
| Проверки J01–J29 | `TESTS.md` |

Приоритет: численные инварианты `docs/`, затем профильные разделы. Имена, порядок и типы полей определяет `contracts/`. Противоречие исправляется одним изменением сразу в контракте, примерах и норме. Схемы манифеста и наблюдений продублированы внутри OpenAPI, копии обновлять вместе. `evidence/` — исследования на 30.12.2026, не норма; скрипты оттуда ходят в сеть.

## Архитектура

```
NWP, ISOC, WIS2, спутники → valley (сервер: загрузка, QC, расчёт, архив)
                              │  valley всегда инициатор, HTTPS + mTLS, /sync/v1
                              ▼
Prometheus, камера → edge (RPi 4: журнал наблюдений, приём пакетов)
                              │  отдельный слушатель только на чтение, /map/v1
                              ▼
                     браузер в сети хижины, без интернета
```

- `edge` не считает прогноз и не ходит в интернет. Без связи он отдаёт последний целый выпуск с честным возрастом.
- `crates/ala` — общая библиотека, `crates/valley` и `crates/edge` — бинарники, `crates/lab` — стенд, который запускает их же в отдельных пространствах имён без выхода в сеть. Тестам `lab` нужны собранные `valley` и `edge`, поэтому запускать их со всем workspace. Модули создаются на своём шаге, без пустых заготовок. Границы модулей: `domain` (типы и единицы, без часов ОС, сети и SQL), `ingest`, `geo`, `core` (чистый расчёт над неизменяемым снимком), `store`, `wire` (формат пакета, общий для обеих платформ), `valley`, `edge`, `lab`. GDAL/PROJ и ecCodes подключаются только в `crates/valley`, не через feature в `ala`: Cargo объединяет features при сборке workspace, и библиотеки попали бы в `edge`.
- `unwrap`, `expect`, `panic!` и `unsafe` вне тестов запрещены линтами workspace.
- Выпуск: манифест, `static` (2 плоскости) и 72–84 часовых объекта по 18 плоскостей i16 LE, каждый отдельным Zstd-фреймом. Передаётся блоками по 256 КиБ, активируется атомарно через commit.
- Python в комплекте только вспомогательный. Код продукта, включая декодирование и синхронизацию, — на Rust.
- `$SPEC/lab` — эталонные функции и векторы для тестов, не заготовка сервиса. Погода в DEMO и `fixtures/` синтетическая.

## Инварианты, которые легко нарушить

- **Нет данных из будущего.** В расчёт идут только записи с `ready_at ≤ cutoff`, наблюдения ещё и с `observed_at ≤ cutoff`. Исправленная запись — новая ревизия, старая сохраняется.
- **Сначала ревизия, потом качество.** Из видимых к отсечке берётся последняя ревизия, и только затем проверяется QC. К прежней `ok` после отзыва не возвращаться. Готовность и время измерения — `UtcInstant`, до секунд не обрезать.
- **Пропуск не равен нулю.** Нет данных — это `null` / `−32768`, а не штиль, сухо или 0 %. Хвост прогноза не достраивать.
- **Накопления** вычитать только внутри одного запуска, участника и начала окна. Максимум за 3 ч не превращать в часовой. Поэтому `p_gust = null` сейчас штатно.
- **Один голос на семейство.** `ifs025`, `ifs_o1280` и контроль IFS ENS — это один IFS. AIFS по умолчанию считается только в тени. С `sources.aifs_temperature: true` она даёт голос IFS в температуре и её диапазоне и больше нигде. Высоту её узла брать только из её геопотенциала. Журнал `baseline-1` от ключа не зависит, рядом пишется `baseline-1/aifs`.
- **Высоты.** HMA задана над эллипсоидом, продукт — над EGM2008 (`H = h − N`), геоид вычитать один раз. Отметка станции 3370 м, высота DEM в её ячейке и высота модели — разные поля.
- **Сетка.** Строки с севера на юг, столбцы с запада на восток, индексы с нуля. Станция — `[row 51, col 59]`. Другая сетка — другой `stream`, прежний называет `state_stream`, см. `config/README.md`. Восточная и южная границы исключены.
- **Режимы** `synthetic`, `shadow`, `operational` не смешиваются. Бит 64 (synthetic) обязателен в синтетике и запрещён в остальных.
- **`seq` и `high_water` никогда не уменьшаются.** Откат данных — новый выпуск с большим `seq`.
- **Район** описан в настройках: `area.name`, `station.name`, `timezone`, `map.basemap_dir`, порядок в `config/README.md`. В коде страницы названия, ячейку станции и размер сетки не писать, брать из `PLACE` в `data.js`. Зону UTM задаёт `area.crs`: код EPSG в коде не писать, брать из `grid.zone()`. Другая зона — другая сетка и другой `stream`. Область моделей, точки IFS 9 км и прямоугольники спутников считаются из `area` и `station`, числами в коде их не писать. Файлы другого района описывает `terrain.originals`, проверку сумм не отключать. Смещение от UTC брать из `ProjectSettings::utc_offset()` и передавать в `core` аргументом, 6 часов в коде не писать. Станции WIS2 задаёт `sources.wis2_stations`, имена встроенных станций и `REGION_AREA` не менять: по ним различаются ряды журнала. Новый ключ настроек делать необязательным.
- **Ветер по рельефу** включается разделом `terrain.wind` в `weather-forecast-valley.yaml`, порядок в `config/README.md`. T1, W1 и журнал хижины берут прежний ветер.
- **Кандидаты температуры** считаются только в журнал `valley`. Они не меняют карту, `seq`, пакет и ответы API, даже при успешном отчёте.
- **Три разных режима.** `mode` поставки, `mode` в `weather-forecast-temp-eval.yaml` и `availability_mode` отчёта не связаны.
- **Расчёт W1 из `$WINDOWS`** остаётся в долине, выключен или в тени. Он не меняет карту, `seq`, пакет и ответы API, его режим не зависит от режима T1. Публичны только сводки уже выданных часов в отдельной вкладке, без общего балла, вероятности за выход и совета, когда идти.
- **Репозиторий открытый** (`origin` — `ala-archa/weather-forecast`), из него собирает Guix. Измерения из `reference/` и `evidence/` публиковать можно, но в приложение и образ их не включать: они нужны только тестам. Секреты, рабочие ключи и сборы испытаний в git не класть, перед отправкой проверять `ripsecrets`.
- **По умолчанию выключены** ледниковая поправка, поправка по местному датчику, RH, свет, признаки камеры и обученные модели. Включать только по критериям `docs/04-test-release.md`; отрицательный результат эксперимента тоже завершает шаг.
- **Способ загрузки — не источник.** GFS из NOMADS и из S3 — один `gfs025`, различаются только `parser` и адрес. Так же `ifs_o1280` из API и из хранилища Open-Meteo: запуск берётся целиком из одного места. Строки GRIB с юга на север переворачивает только `grib.rs`. `ensemble_wind`, `gfs_window`, `open_meteo_storage` и `mirrors` описаны в `config/README.md`. Запуск ансамбля без ветра целый, вместо него не брать старый с ветром.
- **Загрузка моделей.** На Range-запрос принимать только 206, при 200 сразу прерывать чтение. Все источники делят один суточный бюджет трафика.
- Время внутри — UTC через внедряемый `Clock`, в интерфейсе Asia/Bishkek. Неизвестный или повторный ключ YAML — ошибка старта.
