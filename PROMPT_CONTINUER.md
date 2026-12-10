# Prompt pour continuer — serveur Relay

## Contexte

Tu reprends le serveur Relay (`server/`) : serveur multijoueur self-hosted en
Rust, logique pure, testé avec des clients headless.

À lire avant toute modification :

1. [README.md](README.md) — architecture, protocole, chiffrement, config, API Lua.
2. [ROADMAP.md](ROADMAP.md) — état, mesure de référence, reste à faire.
3. [EVOLUTIONS.md](EVOLUTIONS.md) — directions à plus long terme.

## Mission

Prendre le premier item de « Reste à faire » dans `ROADMAP.md`. Pour chaque item :
conception d'abord, tests, code, vérification réelle (serveur + `relay-client`),
mise à jour de la documentation. Pour la performance, mesurer avant et après.

## Règles impératives

1. `relay-transport` n'utilise aucune crate réseau : `std::net` + `bincode`,
   `crc32fast`, `thiserror`. La crypto vit dans `relay-crypto`.
2. Le serveur démarre sans aucun fichier du jeu et le dépôt ne contient ni
   binaire, ni contenu protégé, ni nom de jeu commercial.
3. Server-authoritative : toute modification d'état passe par la validation du
   tick ou par un événement Lua déclaré ; l'uid et `source` viennent du serveur.
4. Données durables indexées par `account_id`, jamais par l'uid de session.
5. `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`
   doivent passer.
6. Toute fonction publique a une docstring (contrat, invariants).
7. Pas de valeur en dur : `server.cfg` ou constante nommée.
8. Changement incompatible du format réseau = bump de `PROTOCOL_VERSION`.

## Commandes

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p relay-server -- -c server.cfg
cargo run -p relay-client -- --demo
cargo run -p relay-server -- -c server.cfg reset-token NOM
```
