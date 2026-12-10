# Relay — serveur multijoueur self-hosted (prototype)

Serveur logique dédié en Rust : synchronisation des positions, validation
côté serveur, scripts Lua sandboxés et base SQLite. Il démarre **sans aucun
fichier du jeu** et se teste avec des clients headless. L'intégration dans un
client en jeu (via la couche de compatibilité) est une étape ultérieure.

Suite du projet : [ROADMAP.md](ROADMAP.md), [EVOLUTIONS.md](EVOLUTIONS.md).
Reprise par un agent : [PROMPT_CONTINUER.md](PROMPT_CONTINUER.md).

## Architecture

```
crates/
  protocol/   relay-protocol   format binaire : en-tête 14 o, CRC32, messages bincode
  crypto/     relay-crypto     X25519, ChaCha20-Poly1305, anti-rejeu
  transport/  relay-transport  UDP chiffré et fiable (std::net)
  lua/        relay-lua        runtime Lua 5.4 sandboxé, API événements, SQLite
  sdk/        relay-sdk        client Rust non bloquant pour les jeux et outils
  server/     relay-server     config, tick, validation, diffusion, scripts, console
  client/     relay-client     joueurs simulés headless
resources/
  chat/          chat texte avec journal SQLite
  money_donor/   don d'argent atomique entre joueurs
```

Flux d'un tick (30 Hz par défaut) : console → lecture réseau → validation des
états → événements aux scripts → envoi des événements produits → diffusion des
états à chaque joueur, limitée à sa zone d'intérêt et regroupée par datagramme
(environ 90 joueurs par datagramme de 1200 o).

Ctrl-C arrête la boucle, déclenche `relay:server_stopping`, déconnecte chaque
joueur et ferme la base.

### Messages (`relay-protocol`, version 3)

| Type | Sens | Contenu |
|---|---|---|
| `PlayerState` | client → serveur | position, cap, vitesse, assis, véhicule |
| `VehicleState` | client → serveur | véhicule, envoyé par son conducteur |
| `PlayerStates`, `VehicleStates` | serveur → client | numéro de tick + lot d'états |
| `PositionRejected` | serveur → client | raison + dernier état accepté |
| `NetEvent` | les deux | événement nommé + arguments (nil, bool, int, float, chaîne, liste) |

`PlayerStates` utilise un format compact (12 o par joueur à pied) : position en
pas de 1/128 m par rapport à une origine commune au lot (erreur < 1 cm), cap sur
8 bits (erreur ≤ 0,7°), vitesse en pas de 1/128 m/s. Les autres messages gardent
leurs valeurs exactes.

Un véhicule appartient au premier joueur dont `vehicle_uid` le désigne, jusqu'à
ce qu'il en sorte ou parte.

### Transport (UDP)

- Handshake à cookie sans état : `ConnectRequest` → `Challenge` → `ConnectRequest(cookie)` → `Welcome`.
  Une réponse n'est jamais plus grande que la requête (pas d'amplification).
- Trois modes : non fiable (positions), fiable non ordonné, **ordonné**
  (événements ; fragmenté jusqu'à 64 Ko).
- RTT et renvois mesurés par joueur (commande `players`).
- Un module TCP existe mais le serveur ne l'utilise pas.

### Fréquence d'envoi

Chaque joueur reçoit les autres à une fréquence qui dépend de leur distance et de
la foule : les `near_max_players` plus proches (dans `near_radius`) à chaque
tick, les `mid_max_players` suivants (dans `mid_radius`) à `mid_rate_hz`, le
reste à `far_rate_hz`. Un changement survenu entre deux envois n'est pas perdu.
Les véhicules sont envoyés à chaque changement.

### Chiffrement

Chaque session échange des clés X25519 puis chiffre tous ses datagrammes
(ChaCha20-Poly1305, compteur anti-rejeu). Au démarrage le serveur affiche
`server key: <64 hex>`. Un client qui l'épingle (`--server-key`) est protégé
contre l'interception active ; sans épinglage, seulement contre l'écoute
passive. La clé secrète est dans `identity_key_path` : ne la partagez pas.

### Validation côté serveur

L'uid est attribué par le serveur (celui du client est ignoré). Un état est
refusé s'il contient NaN/infini, dépasse `max_vehicle_speed` (vitesse annoncée
ou distance/temps), tourne plus vite que `max_turn_rate`, ou sort du cercle
`[world] radius` autour du spawn. Le client reçoit alors `PositionRejected`
avec le dernier état accepté.

### Comptes

Après la connexion UDP, le serveur envoie `relay:welcome` ; le client doit
alors envoyer `relay:login (nom [, jeton])`. Tant que le login n'a pas réussi,
tout autre message est ignoré et le joueur ne voit pas les autres.

- Sans jeton : création du compte (nom 3–24 caractères `A-Z a-z 0-9 _ -`).
  Le serveur répond `relay:login_ok (uid, account_id, nom, jeton)` ; le jeton
  (256 bits aléatoires) n'est envoyé qu'une fois, seul son SHA-256 est stocké
  (table `accounts`).
- Avec jeton : reconnexion au même compte, `relay:login_ok (..., nil)`.
- Échec : `relay:login_failed (raison)` ; 5 échecs par session = déconnexion.
  Un compte ne peut être connecté qu'une fois à la fois.

Juste après `login_ok`, le serveur envoie au nouveau joueur l'état courant de
tous les autres joueurs connectés (`PlayerStates`, fiable), puis seulement les
changements à chaque tick. Un joueur qui sort de la zone d'intérêt est signalé
par `relay:player_out_of_range (uid)`. Quand un joueur connecté part (déconnexion ou
timeout), les autres clients reçoivent `relay:player_left (uid)`.

L'`uid` reste un identifiant de session ; les données durables des scripts
sont indexées par `account_id`.

## Démarrage

Prérequis : Rust 1.85+ et un compilateur C (Lua et SQLite sont compilés depuis
les sources, rien à installer).

```powershell
cargo build --release
./target/release/relay-server -c server.cfg
```

Jeton perdu : l'admin en génère un nouveau (l'ancien est révoqué, le serveur
peut tourner). Le joueur le place dans `.relay-client/NOM.token`.

```powershell
./target/release/relay-server -c server.cfg reset-token alice
```

Les chemins relatifs de `server.cfg` (`db_path`, `resources_dir`,
`identity_key_path`) sont résolus par rapport au fichier de config.

### Migrations SQLite

Au démarrage, avant de charger les ressources, le serveur applique les migrations
SQL de `crates/server/migrations/` et enregistre la version dans `schema_version`
(une ligne, `id = 1`). La commande `reset-token` applique aussi les migrations
avant de lire les comptes. Aucune commande de mise à niveau supplémentaire n'est
nécessaire.

La version 1 reprend le schéma historique (`accounts`, `balances`, `donations`,
`chat_log`) avec `CREATE TABLE IF NOT EXISTS`. Elle conserve les comptes et leurs
jetons, soldes et historiques ; les tables manquantes sont créées, même si les
ressources fournies sont désactivées. Les tables des ressources personnalisées
et l'ancienne table `player_balances` restent intactes. Cette dernière n'est pas
convertie : ses uid de session ne permettent pas de retrouver les comptes.

Toutes les migrations en attente et leur version sont validées dans une seule
transaction. Une erreur annule la mise à niveau ; une base dont la version est
plus récente que le serveur est refusée. Les scripts Lua peuvent lire la version
mais ne peuvent ni modifier ni remplacer `schema_version`. Utiliser la commande
console `backup` avant une mise à niveau permet de conserver une copie restaurable.

Pour ajouter une évolution : créer le prochain fichier SQL numéroté, l'ajouter
à la fin de `MIGRATIONS` dans `crates/server/src/schema.rs`, puis tester la reprise
d'une base de la version précédente et l'annulation en cas d'erreur. Ne pas
modifier une migration déjà publiée, ni y inclure `BEGIN` / `COMMIT` / `ROLLBACK`
(la transaction est gérée par Rust). Les schémas des ressources tierces restent
sous la responsabilité de leurs auteurs.

### Console

Commandes à taper dans le terminal du serveur :

| Commande | Effet |
|---|---|
| `players` | joueurs connectés, adresse, RTT, renvois |
| `kick <uid>` | déconnecte un joueur |
| `reset-token <nom>` | nouveau jeton pour un compte |
| `restart <ressource>` | recharge le script ; l'ancien reste si le nouveau échoue |
| `backup <fichier>` | copie cohérente de la base (le fichier ne doit pas exister) |

### Client headless

Le crate [`relay-sdk`](crates/sdk/) fournit le même handshake, login, envoi
d'état et événements fiables que le client headless. Son API est non bloquante :
appelez `poll` à chaque tick, puis `send_state` et `trigger` après login. Il
accepte une clé publique épinglée et laisse la sauvegarde du jeton à l'application.
Le client headless est lui-même construit sur ce SDK. La version initiale est
`0.1.0` ; les intégrateurs peuvent la pinner par version de crate ou tag Git.

Test d'interopérabilité avec le vrai serveur et la ressource Lua `chat` :
`server::tests::rust_sdk_connects_logs_in_and_uses_server_resource_events`.
Il vérifie le handshake avec clé épinglée, la création de compte, l'envoi d'un
état et un aller-retour d'événement de bout en bout.

```powershell
# Scénario complet : 2 joueurs, chat "Bonjour" puis don de 1000 $ (code de sortie 0 = OK)
cargo run -p relay-client -- --demo

# Joueur nommé : 1re fois crée le compte, ensuite réutilise le jeton sauvé.
# En quittant, le client envoie Disconnect (session libérée tout de suite).
cargo run -p relay-client -- --name alice --seconds 30

# Dans un 2e terminal : envoie un message puis un don à l'uid 1
cargo run -p relay-client -- --say "Bonjour" --give 1 1000 --seconds 5
```

Options : `--server ADDR` (défaut `127.0.0.1:41760`), `--players N`,
`--seconds S`, `--say TEXTE`, `--give UID MONTANT`, `--demo`,
`--name NOM` (`NOM_i` si plusieurs joueurs ; défaut : nom unique par processus),
`--profile DOSSIER` (jetons `NOM.token`, défaut `.relay-client/`),
`--server-key HEX` (refuse un serveur dont la clé diffère),
`--spread M` (disperse les joueurs sur un disque de rayon M, pour les tests de
charge).

Écoute brute du transport (affiche les messages décodés) :

```powershell
cargo run -p relay-transport --example listen -- 0.0.0.0:41760
```

## Configuration (`server.cfg`)

Clé inconnue ou valeur hors limites = erreur au démarrage.

| Section | Clé | Défaut | Rôle |
|---|---|---|---|
| server | `name`, `game_mode` | | Libellés |
| server | `tick_rate_hz` | 30 | Fréquence du tick (1–240) |
| server | `udp_port`, `tcp_port` | 41760 | Ports (peuvent être identiques) |
| server | `max_players` | 128 | Sessions simultanées |
| server | `db_path` | `server.db` | Fichier SQLite (`:memory:` possible) |
| server | `watchdog_ms` | 50 | Alerte si un tick dépasse cette durée |
| server | `log_level` | `info` | `off`, `error`, `warn`, `info`, `debug` |
| server | `stats_interval_s` | 60 | Résumé tick p50/p99 et débit, plus une ligne `profile:` (temps par phase) ; 0 = jamais |
| performance | `udp_broadcast_size` | 1200 | Taille max d'un datagramme |
| performance | `interest_radius` | 150.0 | Distance de visibilité (m) ; 0 = illimitée |
| performance | `near_radius`, `near_max_players` | 50.0, 24 | Joueurs envoyés à chaque tick |
| performance | `mid_radius`, `mid_max_players` | 100.0, 32 | Joueurs envoyés à `mid_rate_hz` |
| performance | `mid_rate_hz`, `far_rate_hz` | 10, 3 | Envois par seconde à moyenne et longue distance |
| performance | `max_logins_per_tick` | 2 | Connexions traitées par tick ; les autres attendent |
| performance | `send_thread` | true | Envoi réseau dans un thread séparé |
| performance | `max_vehicles` | 200 | Véhicules simultanés |
| performance | `max_objects` | 500 | Non utilisé |
| security | `identity_key_path` | vide | Fichier de la clé serveur (créé au besoin) ; vide = clé neuve à chaque démarrage |
| security | `max_sessions_per_ip` | 16 | Sessions par adresse IP |
| security | `max_handshakes_per_ip` | 50 | Demandes de connexion par seconde et par IP |
| security | `disconnect_timeout_ms` | 5000 | Session muette → déconnexion |
| security | `max_events_per_second` | 100 | Débit d'événements par joueur et par événement |
| security | `max_vehicle_speed` | 44.7 | Vitesse max (m/s) |
| security | `max_turn_rate` | 6.0 | Variation de cap max (rad/s) |
| world | `radius` | 200.0 | Rayon autorisé autour du spawn (m) |
| world | `spawn_x`, `spawn_y`, `spawn_z` | 0, 0, 16 | Point de spawn |
| resources | `enabled_resources` | `[]` | Ressources chargées au démarrage |
| resources | `resources_dir` | `resources` | Dossier des ressources |
| resources | `lua_call_budget_ms` | 10 | Budget temps par appel de handler |
| resources | `lua_memory_limit_mb` | 32 | Mémoire max par ressource |

## Ressources Lua

Chaque ressource est un dossier `resources/<nom>/` :

- `server.lua` — exécuté par le serveur dans son propre état Lua ;
- `client.lua` — envoyé au joueur après login et exécuté dans le même sandbox,
  sans `DB` ni `TriggerClientEvent` ; `TriggerServerEvent` y envoie au serveur ;
- `manifest.lua` — métadonnées.

### Sandbox

Bibliothèques disponibles : `table`, `string`, `math`, `utf8`, plus `os.time()`
et `os.clock()`. Absents : `io`, `debug`, `package`, `load`, `dofile`,
`require`. Budget temps par appel et plafond mémoire par ressource ; une
boucle infinie lève `script timeout` sans bloquer le serveur.

### API

| Fonction | Rôle |
|---|---|
| `RegisterNetEvent(nom [, fn])` | Autorise les clients à déclencher `nom` (handler optionnel) |
| `AddEventHandler(nom, fn)` | Ajoute un handler (n'ouvre pas l'événement aux clients) |
| `TriggerClientEvent(nom, uid \| -1, ...)` | Envoie à un joueur, ou à tous avec `-1` |
| `TriggerServerEvent(nom, ...)` | Événement local au serveur (`source = -1`) |
| `source` | uid de l'émetteur, fixé par le serveur (`-1` = serveur) |
| `DB.query(sql, ...)` | Lignes résultat (paramètres `?` liés) |
| `DB.execute(sql, ...)` | Nombre de lignes modifiées |
| `DB.transaction(fn)` | `COMMIT`, ou `ROLLBACK` si `fn` lève une erreur |

Une seule instruction SQL par appel ; `ATTACH`, `DETACH`, `VACUUM`, `PRAGMA`
refusés. Arguments d'événement : nil, booléens, nombres, chaînes et listes.
Un événement client est limité à 16 arguments et 1 Ko.

Événements reçus par les clients : `relay:welcome (uid)`, `relay:login_ok`,
`relay:login_failed`, `relay:client_script (ressource, source)`,
`relay:player_left (uid)`, `relay:player_out_of_range (uid)`.

Événements fournis aux scripts serveur : `relay:server_started`,
`relay:player_joined(uid, account_id, nom)` (après login),
`relay:player_left(uid, account_id)`, `relay:server_stopping` (Ctrl-C, juste
avant la déconnexion de tous les joueurs).

Exemple :

```lua
RegisterNetEvent("relay:hello", function(text)
    TriggerClientEvent("relay:hello", -1, source, text)
end)
```

## Développement

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Le workflow [CI Relay](.github/workflows/ci.yml) teste ce
workspace indépendant sur Windows et Ubuntu, avec Rust stable et Rust 1.85.0
(version minimale annoncée). Il utilise `Cargo.lock` avec `--locked` et fait
échouer le job sur un test en échec ou un avertissement Clippy (stable).
Il est déclenché sur chaque PR vers `main` et chaque push vers `main`, ainsi que par la file
de fusion de `main`. Un lancement manuel est aussi possible.

Le test de bout en bout démarre de vrais processus serveur/client, épingle
la clé serveur, crée deux comptes, vérifie le chat puis un don de 1000 $.
Il choisit un port UDP libre et utilise une base et des jetons temporaires ;
le serveur est arrêté et ces fichiers sont supprimés même si le client échoue.
Pour le reproduire, depuis `server/` (Python 3 requis, sans paquet à installer) :

```powershell
cargo build --workspace --bins --locked
python -B ci/smoke.py
python -B ci/migration_smoke.py
```

Le second scénario part d'une base historique sans version, reconnecte le même
compte avec son jeton sauvegardé après deux démarrages, compare toutes les données
de la fixture, puis vérifie le refus d'une version future. Il est aussi exécuté
par la CI sur les quatre combinaisons système/Rust.

Les options `--server CHEMIN` et `--client CHEMIN` sélectionnent d'autres
binaires, par exemple un build release. La CI tourne depuis la racine de ce
dépôt autonome.

## Limites connues

- À 128 joueurs groupés : tick p99 de 9–14 ms (objectif < 5 ms), 14 ko/s par
  joueur (voir [ROADMAP.md](ROADMAP.md)).
- Sans `--server-key`, le client ne vérifie pas l'identité du serveur.
- La validation ne vérifie que la vraisemblance du mouvement (pas de collisions).
- `restart` n'envoie le nouveau `client.lua` qu'aux joueurs qui se connectent ensuite.
- Ancienne table `player_balances` non reprise dans `balances`.

## Licence

MIT OR Apache-2.0.
