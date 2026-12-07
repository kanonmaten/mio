---
title: "CodeRabbit granskar bara på begäran, en gång per 48 minuter"
author: Kanonmaten
date: 2026-12-05
branch: main
id: l-f39c042d
scope: repo
status: active
src: agent
---

Auto-merge kräver ett godkännande, och för det här repot (0 stjärnor, publikt) gör CodeRabbit inga automatiska granskningar: kommentaren `@coderabbitai review` är enda vägen, och kvoten räcker till ungefär en granskning per 48 minuter. Svaret "Review rate limited. More included reviews will be available in N minutes" säger när nästa går igenom.

Räkna därför med att en kö av PR:ar tar timmar, inte minuter: sju PR:ar 2026-12-05 tog cirka 48 minuter var. Två saker som sparar tid: sätt auto-merge direkt när PR:en skapas (`gh pr merge <n> --auto --squash --delete-branch`, och kontrollera numret — att slarva dit grannnumret armar en Dependabot-PR i stället), och lägg inte en PR till i kön för småsaker som kan följa med nästa.

Granskningen är inkrementell: den granskar den nya commiten, inte om hela PR:en. Godkännandet kommer som en egen review när den är nöjd, så en gammal CHANGES_REQUESTED kan ligga kvar och se ut som ett hinder länge efter att anledningen är rättad — titta på `pulls/<n>/reviews` med tidsstämplar, inte bara på `reviewDecision`. CI på exact commit styr ändå: Xcode-jobb som "skipping" räknas som godkända när PR:en inte rör appen.
