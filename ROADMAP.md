# Roadmap — serveur Relay

État au 2026-12-10.

Un item est terminé quand : il a des tests, `cargo test --workspace` et
`cargo clippy --workspace --all-targets -- -D warnings` passent, son critère
d'acceptation est vérifié et la documentation est à jour.

## Vue d'ensemble

| Jalon | Sujet | État |
|---|---|---|
| M0 | Prototype (protocole, transport, tick, Lua, comptes) | fait |
| M1 | Monde cohérent | fait |
| M2 | Sécurité réseau | fait |
| M3 | Transport complet | fait |
| M4 | Performance | livré ; objectif tick p99 < 5 ms non atteint (9–14 ms) |
| M5 | Exploitation | partiel |
| M6 | Scripts côté client | fait |
| M7 | SDK client | Rust 0.1.0 livré ; ABI C à faire |
| M8 | Interpolation et prédiction | à faire |
| M9 | Monde étendu et entités génériques | à faire |

Ordre de travail : M5 → nettoyage → M7 → M8 → M9.

## Fait

- **M0** : protocole binaire avec CRC32, UDP sur `std::net`, tick fixe avec
  watchdog, validation serveur, Lua sandboxé, SQLite, comptes par jeton
  (SHA-256 stocké), ressources `chat` et `money_donor`, client headless.
- **M1** : snapshot à l'arrivée, départs annoncés, tick dans les lots d'états
  (protocole v2), véhicules avec conducteur et budget, heartbeats retirés.
- **M2** : X25519 + ChaCha20-Poly1305, anti-rejeu, clé serveur épinglable,
  limites par IP, SQL borné par le budget Lua, taille des événements bornée.
- **M3** : canal ordonné avec fragmentation (64 Ko), RTT et renvois par pair.
- **M6** : `client.lua` envoyé au login, exécuté en sandbox sans `DB`.

Tests au 2026-12-10 : crypto 5, protocol 26, transport 37, lua 31, server 70,
client 3 (172 au total).

## Mesure de référence (avant M4)

128 clients headless sur la même machine que le serveur, build release, tous
dans la même zone d'intérêt (pire cas), 30 Hz.

| Mesure | Résultat | Objectif |
|---|---|---|
| tick p50 | 12 ms | |
| tick p99, régime stable | 22–40 ms | < 5 ms |
| sortie par joueur | 83 ko/s | < 20 ko/s |
| pendant les 128 connexions simultanées | ticks jusqu'à 440 ms | < 50 ms |

Reproduire : dans une copie de `server.cfg`, mettre `max_sessions_per_ip = 200`,
`max_handshakes_per_ip = 5000`, `stats_interval_s = 5`, puis

```powershell
cargo run --release -p relay-server -- -c charge.cfg
```

```powershell
cargo run --release -p relay-client -- --players 128 --seconds 22
```

## M4 — Performance (livré le 2026-12-09)

| # | Travail | Critère | Résultat |
|---|---|---|---|
| 4.1 | Profiler le tick | répartition publiée | fait, voir ci-dessous |
| 4.3 | États quantifiés (protocole v3) | ≤ 12 o par joueur, erreur < 1 cm | atteint (12 o à pied, uid < 16384 ; l'id de véhicule s'ajoute pour un passager), proptest |
| 4.4 | Fréquence selon distance et foule : 30 / 10 / 3 Hz | < 20 ko/s par joueur | atteint : 13–14 ko/s groupés, 9 ko/s dispersés sur 150 m |
| 4.2 | Étaler les connexions | 128 connexions sans tick > 50 ms | atteint ; la cause principale était l'écriture des logs dans le tick, déplacée dans un thread |
| 4.6 | Envoi hors du thread de tick | tick p99 < 5 ms | **non atteint** : 9–14 ms (p50 2–6 ms) |
| 4.5 | Compression delta | seulement si 4.3 et 4.4 ne suffisent pas | non développée : ils suffisent |

### Mesure après M4

Même banc que la mesure de référence.

| Mesure | Avant | Après | Objectif |
|---|---|---|---|
| tick p50 | 12 ms | 2–6 ms | |
| tick p99, régime stable | 22–40 ms | 9–14 ms | < 5 ms |
| sortie par joueur | 83 ko/s | 13–14 ko/s | < 20 ko/s |
| pendant les connexions | jusqu'à 440 ms | aucun tick > 50 ms | < 50 ms |

`send_thread`, comparaison alternée (avant l'optimisation de la sélection) :
p99 34–46 ms sans, 14–28 ms avec.

Reste du tick : sélection des voisins (~40 %), chiffrement (~23 %), réception
(~25 %), encodage (~10 %). Piste pour passer sous 5 ms : répartir sélection,
encodage et chiffrement par destinataire sur plusieurs threads. Monter la
priorité du processus n'a rien changé. Les clients tournent sur la même machine :
refaire la mesure avec un générateur de charge séparé avant d'investir.
### 4.1 — Répartition du tick (fait, 2026-12-09)

128 joueurs, même banc que la mesure de référence (32 s), moyenne des quatre
fenêtres de 5 s en régime stable : environ 21 ms de travail par tick pour
362 datagrammes.

| Phase | ms par tick | Part |
|---|---|---|
| `send_to` (système) | 10,9 | 52 % |
| sélection (zone d'intérêt, lots) | 4,9 | 23 % |
| trame et chiffrement | 3,1 | 15 % |
| réception | 1,1 | 5 % |
| encodage | 0,9 | 4 % |
| traitement des messages et scripts | 0,07 | < 1 % |

- Hypothèse confirmée : `send_to` et chiffrement font les deux tiers du tick,
  soit environ 30 µs de `send_to` par datagramme.
- Le filtrage n'est pas négligeable (près d'un quart), mais passe après.
- Pendant les connexions, le traitement des messages monte à 5 ms en moyenne
  (p99 du tick : 89 ms sur la première fenêtre).
- Mesure sur boucle locale Windows, clients sur la même machine : les durées
  absolues varient d'une fenêtre à l'autre (p50 de 12 à 20 ms), les parts sont
  stables hors phase de connexion.

La ligne `profile:` écrite avec le résumé périodique permet de refaire la mesure.

## M5 — Exploitation

Déjà fait : logs avec niveaux, résumé périodique, console `players` / `kick` /
`reset-token` / `restart` / `backup`.

| # | Travail | Critère d'acceptation |
|---|---|---|
| 5.1 | CI : tests et clippy sur Windows et Linux — implémentée, premier run GitHub à confirmer | un PR cassant un test est signalé |
| 5.2 | Migrations SQL versionnées (table `schema_version`) — livré le 2026-12-10 | une base d'une version précédente démarre sans perte |
| 5.3 | Service Windows, unité systemd, image conteneur | installation et redémarrage automatique vérifiés sur les trois |
| 5.4 | Sauvegarde planifiée (intervalle et rétention dans `server.cfg`) | restauration d'une sauvegarde testée |
| 5.5 | `restart` renvoie le nouveau `client.lua` aux joueurs connectés | test : le client exécute la nouvelle version |

### 5.1 — CI du workspace Relay

Workflow : [ci.yml](.github/workflows/ci.yml). Matrice Windows /
Ubuntu × Rust stable / 1.85.0 ; tests avec `--locked`, Clippy sans avertissement
sur stable, compilation des binaires et scénario réel chat/don sur chaque job.
Actions épinglées par SHA, permissions de lecture seules, aucun secret requis.

Le minimum Rust 1.85 a été vérifié : les chaînes `if let` du client, non prises
en charge par cette version, sont remplacées par une syntaxe compatible. Deux
tests couvrent les départs et les notifications de sortie de portée, y compris
les identifiants invalides.

Le script `ci/smoke.py` isole la base, les jetons et le port réseau du serveur
de développement. Il attend l'annonce du port et de la clé, lance `--demo`
avec la clé épinglée, vérifie chat et don et nettoie les processus et fichiers
temporaires en cas de succès ou d'échec. Voir les commandes dans `README.md`.

Vérifications locales du 2026-12-09 :

| Système | Rust | Tests | Scénario réel | Clippy |
|---|---|---|---|---|
| Windows natif | 1.85.0 | 166 réussis | chat + don réussis | non lancé sur cette version |
| Windows natif | stable 1.100.1 | 166 réussis | chat + don réussis | sans avertissement |
| Ubuntu 24.04 via WSL | 1.85.0 | 166 réussis | chat + don réussis | non lancé sur cette version |
| Ubuntu 24.04 via WSL | stable 1.100.1 | 166 réussis | chat + don réussis | sans avertissement |

Workflow validé par Actionlint 1.7.12. Chemin d'échec vérifié sous Windows :
un client introuvable produit une erreur et le processus serveur est bien arrêté.

La vérification du signalement effectif d'un PR cassé sur GitHub reste à faire
après publication du workflow ; elle ne peut pas être déduite des tests locaux.
Le développement fonctionnel suivant est **5.3 : déploiement en service**.

### 5.2 — Migrations SQL versionnées (livré le 2026-12-10)

- Migration initiale des comptes, soldes, dons et messages ; adoption des bases
  sans version sans remplacement des données ou tables personnalisées.
- Mise à niveau avant le chargement des scripts et dans `reset-token`, transaction
  unique, reprise sans réapplication des étapes, refus des versions futures.
- Métadonnées protégées contre les écritures et le masquage par les scripts Lua.
- Tests : passage de v1 à v2 avec ajout de colonne, idempotence, rollback de toutes
  les étapes en attente, erreur sur une base neuve, version future, sauvegarde
  de la version, conservation des données historiques sur deux démarrages.
- `ci/migration_smoke.py` vérifie avec les binaires réels la reconnexion du compte
  historique avec son jeton, l'intégrité de six tables après deux démarrages et
  le refus d'une version future. Ce scénario est intégré à la matrice CI.

Vérifications locales du 2026-12-10 : 172 tests et Clippy sans avertissement
sous Windows et Ubuntu 24.04 via WSL avec Rust stable ; compatibilité Rust 1.85
testée également. Les scénarios réels chat/don et migration/reconnexion passent
sur les deux systèmes. Le workflow mis à jour passe Actionlint.

`player_balances` reste conservée et non convertie (voir N.4). Aucun changement du
protocole réseau ni ajout de configuration. Les premières exécutions GitHub des
workflows locaux restent à confirmer après publication.

## Nettoyage

| # | Travail | Remarque |
|---|---|---|
| N.1 | Retirer le module TCP et `tcp_port` | le canal ordonné couvre le besoin ; **décision à confirmer** |
| N.2 | Retirer `max_objects` | à reprendre avec les entités génériques (M9) |
| N.3 | Sortir la diffusion de `server.rs` dans son module | |
| N.4 | Table `player_balances` des anciennes bases | indexée par uid de session : impossible à rattacher à un compte, à documenter ou supprimer |

## M7 — SDK client C

### M7.1 — SDK Rust (livré le 2026-12-10)

Le crate `relay-sdk` expose un client non bloquant : handshake chiffré, clé
serveur épinglée, login et jeton, envoi d'état joueur/véhicule, événements Lua,
réception de messages et déconnexion. `relay-client` utilise ce crate.
Version initiale : `0.1.0`.

Le test `server::tests::rust_sdk_connects_logs_in_and_uses_server_resource_events`
utilise le vrai serveur local et la ressource `chat` : il valide l'identité
épinglée, crée un compte, envoie l'état joueur puis vérifie l'aller-retour chat.

### M7.2 — ABI C

Bibliothèque `relay-sdk` (DLL / `.so` + en-tête C) au-dessus de `transport`,
`crypto` et `protocol` : `connect`, `login`, `send_state`, `poll_events`,
`trigger`.

Critère : un programme C de moins de 100 lignes se connecte, envoie sa position
et reçoit un message de chat. Contrainte : le workspace interdit `unsafe`, il
faudra une exception limitée à ce crate.

## M8 — Interpolation et prédiction

Dans le SDK : tampon d'interpolation (~100 ms) basé sur le tick, prédiction
locale, réconciliation sur `PositionRejected`.

Critère : avec 100 ms de latence et 5 % de perte simulées, aucun saut visible
supérieur à 0,5 m dans un petit client 3D de démonstration.

## M9 — Monde étendu et entités génériques

Grille de cellules à la place du `radius`, entités avec propriétaire et champs
synchronisés déclarés à la place des types fixes joueur / véhicule.

Critère : ajouter un champ synchronisé ne change pas le format réseau.

## Au-delà

Combat autoritaire, instances multiples, anti-triche serveur : voir
[EVOLUTIONS.md](EVOLUTIONS.md).

## Décisions en attente

- Retirer le TCP (N.1).
- Dépôt autonome Relay créé ; le SDK reste à développer avant l'intégration LARP.
- Moteur du client 3D de démonstration (M8).
