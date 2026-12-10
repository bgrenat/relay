# Propositions d'évolution

Cas d'étude : un jeu AAA en monde ouvert sur PC, avec un mode en ligne, dont le
client se connecterait à Relay.

## Préalable : le droit de le faire

Brancher un jeu commercial sur un serveur tiers n'est pas qu'une question
technique. Deux voies sont saines :

- l'éditeur fournit un SDK ou autorise les serveurs communautaires ;
- le client est un jeu que vous développez.

Contourner un anti-triche, une protection ou le service en ligne officiel est
hors périmètre. Le dépôt ne contient ni fichier de jeu ni nom commercial.

## Écart entre Relay et ce besoin

| Sujet | Relay aujourd'hui | Nécessaire |
|---|---|---|
| Monde | un cercle de 200 m | des dizaines de km² découpés en cellules |
| Joueurs | 128, un processus, un thread | des centaines par carte, plusieurs processus |
| État | position, cap, vitesse | animations, santé, armes, passagers, dégâts |
| Autorité | vraisemblance du mouvement | combat, inventaire et économie décidés serveur |
| Physique | aucune | collisions, compensation de latence |
| PNJ et trafic | aucun | possession par un client proche ou simulation serveur |
| Comptes | nom + jeton | identité externe, bannissements, rôles |

## Propositions, par ordre

### E1. SDK client en bibliothèque C

Une bibliothèque `relay-sdk` (DLL + en-tête C) qui reprend transport, crypto et
protocole : `connect`, `login`, `send_state`, `poll_events`. Un moteur de jeu
s'y branche sans connaître le format réseau. C'est le prérequis de tout le reste.

### E2. Interpolation et prédiction

Le tick est déjà dans les lots d'états. Il faut, côté SDK : tampon
d'interpolation (~100 ms) pour les autres joueurs, prédiction locale et
réconciliation sur `PositionRejected`.

### E3. Monde en cellules

Grille spatiale pour la zone d'intérêt, coordonnées relatives à la cellule
(précision loin de l'origine et états plus petits), remplacement du `radius`.

### E4. Réplication générique d'entités

Remplacer les types fixes joueur/véhicule par des entités avec composants
déclarés, un propriétaire et des champs synchronisés. Ajouter un état devient
une déclaration, pas un changement de protocole.

### E5. Combat autoritaire

Santé et inventaire en base, événements de tir validés (cadence, portée, ligne
de vue), historique des positions sur ~1 s pour la compensation de latence.

### E6. Instances et passage de cellule

Un processus par zone ou par session, un répartiteur qui attribue les joueurs,
transfert de session entre processus, PostgreSQL à la place de SQLite.

### E7. Écosystème de ressources

Manifeste avec dépendances et permissions, événements typés, rechargement à
chaud côté client, fichiers (modèles, sons créés par l'auteur du serveur)
téléchargés avec empreinte.

### E8. Anti-triche côté serveur

Journal des refus par compte, score de suspicion, bannissement, rejeu d'une
session. Le client n'est jamais considéré comme fiable.

## Ordre conseillé

E1, E2 et E3-E4 correspondent aux jalons M7, M8 et M9 de [ROADMAP.md](ROADMAP.md).

Performance (ROADMAP M4) → E1 → E2 → E3 → E4, puis E5 à E8 selon le type de jeu.
Une démonstration avec un petit client 3D maison après E2 validerait la chaîne
sans dépendre d'aucun jeu commercial.
