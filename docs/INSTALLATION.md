# Bygga och installera Mio

Datorn ska vara uppsatt först (Pianissimo, AI-gatewayen och Tailscale); ordningen står i [README](../README.md#kom-igång). [Status](STATUS.md) visar vad som faktiskt har byggts och provats.

Telefonen behöver iOS 27.0 eller senare (först provad på iPhone 16 Pro). GitHub Actions bygger en osignerad IPA med Xcode 27, och SideStore signerar och installerar den på telefonen. Ingen Mac behövs.

## Bygg och installera

1. Uppdatera datorn först om serverkoden ändrats: `git pull`, sedan `transcription-server/install.sh` och `server/install.sh` (på Windows finns kommandona i [README](../README.md#kom-igång); gatewayens körs som administratör). Tokens behålls, så telefonen behöver inte paras om.
2. Kontrollera att **Verifiera Mio på Linux** är grön för den commit du ska bygga.
3. **Bygg Mio IPA** startar av sig själv vid varje push till `main` som ändrar appen, och IPA:n är klar efter ett par minuter. Annars: **Actions → Bygg Mio IPA → Run workflow** på `main`. Körningen bygger Release, kontrollerar IPA:n och kör XCTest på en iOS 27-simulator. UI-proven och concurrencydiagnostiken körs varje natt, på `v*`-taggar och när du kryssar i `uitester` och `diagnostik` vid en manuell körning.
4. Hämta artifacten **Mio-IPA** (sparas 14 dagar) och packa upp ZIP-filen en gång. Den innehåller `Mio-unsigned.ipa` och `Mio-buildinfo.txt` med commit och SHA-256. Flytta IPA:n till Filer på telefonen.
5. Telefonen på Wi-Fi med LocalDevVPN påslaget: **SideStore → My Apps → +** och välj IPA:n. Appen heter `app.mio.assistant`; en uppdatering behåller dina data.
6. Slå på Tailscale igen efter LocalDevVPN, öppna Mio och kör [helhetstestet](TESTPLAN_HELHET.md).

Ett grönt simulatorjobb bevisar inte mikrofon, bakgrund eller funktion på en riktig telefon.

## SideStore: första installation och förnyelse

För en ny dator eller telefon, följ SideStores egna [förkrav](https://docs.sidestore.io/docs/installation/prerequisites) och [iLoader-guide](https://docs.sidestore.io/docs/installation/install), eftersom de ändras. I korthet:

1. Installera LocalDevVPN på telefonen och iLoader på datorn, från de länkar SideStore anger.
2. Anslut telefonen med kabel och godkänn parkopplingen.
3. Installera SideStore med iLoader, godkänn utvecklarappen och slå på Utvecklarläge på telefonen.
4. Logga in i SideStore med samma Apple-konto som signerar.

Gratiskontots signatur gäller i sju dagar. Förnya innan dess: Wi-Fi och LocalDevVPN på, sedan **My Apps → Refresh All**. Har SideStore hunnit gå ut kan iLoader behövas igen. Radera inte Mio för att lösa ett signeringsproblem, då försvinner dina data.

Pairing-filer, certifikat och Apple-uppgifter hör aldrig hemma i repot. Vid problem: [SideStores felsökning](https://docs.sidestore.io/docs/troubleshooting) och [FAQ](https://docs.sidestore.io/docs/faq).

## Live Activity (otestat)

IPA:n innehåller tillägget `MioWidgets.appex` (`app.mio.assistant.widgets`) för "Lyssnar"-rutan på låsskärmen och i Dynamic Island. SideStore signerar det som ett andra app-ID, vilket räknas mot gratiskontots veckogräns. Syns rutan aldrig: kontrollera **Inställningar → Mio → Live Activities** och notera eventuellt fel från SideStore.

## Alternativ: direkt med Xcode

Kräver en Mac som stöder vald Xcode-version och telefonens iOS. Kontrollera [Apples kompatibilitetstabell](https://developer.apple.com/xcode/system-requirements); Monterey kan inte bygga detta projekt.

1. Hämta repot och öppna `Mio.xcodeproj`.
2. Lägg till Apple-kontot i Xcode Settings. På app-target **Mio**, välj **Signing & Capabilities → Automatically manage signing → Personal Team**.
3. Behåll `app.mio.assistant` som bundle identifier, annars installeras en ny app utan dina data.
4. Anslut iPhone med datakabel, lås upp, välj Lita på och slutför parkopplingen i Xcodes enhetshantering.
5. Aktivera **Inställningar → Integritet och säkerhet → Utvecklarläge** på telefonen och starta om om iOS begär det.
6. Välj scheme **Mio**, fysisk iPhone och **Product → Run** (`⌘R`). Godkänn utvecklarcertifikatet i telefonens **VPN och enhetshantering** om det krävs.
7. Välj en iPhone-simulator och kör **Product → Test** (`⌘U`) för XCTest. Ljud går bara att prova på telefonen.

## Felsökning

| Situation | Åtgärd |
|---|---|
| `mio-pair` visar ingen kod | Kör `server/install.sh` först. På Windows: `powershell -ExecutionPolicy Bypass -File .\server\install.ps1` i en PowerShell som administratör. Saknar koden transkriptionen: installera Pianissimo och kör `mio-pair` igen |
| Transkription offline | Datorn vaken, `transcription-server/check.sh` redo (Windows: aktiviteten `Mio Pianissimo` körs i Schemaläggaren), Tailscale på i båda enheterna. Se [Pianissimo-guiden](../transcription-server/README.md) |
| AI svarar inte | `systemctl status mio-gateway` på datorn, eller `Get-Service mio-gateway` på Windows; se [gatewayguiden](../server/README.md) |
| `nvidia-smi` säger `Failed to initialize NVML: Driver/library version mismatch` | Kärnmodulen är äldre än `nvidia-utils` efter en drivrutinsuppdatering. Starta om datorn: modulen kan inte laddas om medan KWin håller den, och den gamla kärnans modulkatalog finns ofta inte kvar. En omstart räcker som åtgärd för drivrutinsfelet; kör `transcription-server/install.sh` bara om installationen inte blev klar. Har du stängt av den nattliga modelluppdateringen förblir den avstängd, och skriptet säger hur du slår på den igen |
| `tailscale` säger `client version ... != tailscaled server version ...` | Klienten uppdaterades men daemonen kör vidare på den gamla binären: `sudo systemctl restart tailscaled`. Ingen omstart behövs |
| Mikrofon nekad | Slå på Mio under **Integritet och säkerhet → Mikrofon** |
| Texten stannar efter ett avbrott | Mio startar om mikrofonen själv eller visar notisen "Tryck för att fortsätta lyssna". Annars: välj Fortsätt |
| Raderingen är delvis utförd | Följ bannern och välj Försök slutföra raderingen igen |
| Actions-jobbet är rött | Spara första tydliga felet, stegets namn och körnings-URL; senare fel kan vara följdfel |
| SideStore kan inte förnya | Wi-Fi och LocalDevVPN på; förnya SideStore självt och följ deras felsökning |
| Mio öppnas inte efter en vecka | Signaturen har gått ut: förnya, radera inte appen |

## Verifiera före bygge

Linuxgrinden kör lokala kontroller med syntetiska data. Den publicerar ingenting och gör inga riktiga modellanrop. GitHub kör samma grind vid varje push (workflowen Verifiera Mio på Linux, i en Swift-container som arbetsflödet anger).

Lokalt behövs `git`, Rust med `cargo` och clippy (1.92 eller senare; 1.88 räcker på Windows, där kontrollpanelen hoppas över), `uv` (som hämtar Python 3.12 till Pianissimos tester om det saknas) och `swiftc` (eller `SWIFT_EXECUTABLE`). Verifieraren är ett Rustprogram i `tools/` och kontrollerar arbetskopian den ligger i:

```bash
mio_repo_directory="$(git rev-parse --show-toplevel)"
cargo run --locked --manifest-path "$mio_repo_directory/tools/Cargo.toml" -- verify
# valfritt: --logs-dir /tmp/mio-verification-<revision> --measure-session-store
```

Delstegen går att köra var för sig: `project`, `swift-core`, `capture-recovery`, `concurrency` och `session-store` i stället för `verify` (`--help` visar flaggorna).

| Grind | Täcker | Täcker inte |
|---|---|---|
| Struktur | Projektidentitet, targets, länkar, integritets-/konfigurationsregler, workflowinställningar | SwiftUI/iOS-bygge |
| Rust-gateway | Gateway, leverantörsadaptrar, routing, kvot och sparade räknare, deadlines med fixtures | Nyckel, modellåtkomst, modellkvalitet, installerad tjänst och Tailscale på datorn |
| Privat transkriptions-API | Låst Pythonmiljö, API/cache/deadline med fake-backend | Pianissimo, GPU, svensk kvalitet |
| Portable Swift, capture recovery, strikt concurrency | Modeller, actorpatchar, workflows, återhämtning | AVFoundation, Keychain, URLSession, UIKit/SwiftUI, iOS-filskydd |
| Långhistorik (valfri) | Syntetisk session-store: kodning, patchskrivning, processminne | iPhone, ljud, batteri |

Resultatet är `PASS (Linux synthetic gates)`, `FAIL` (exitkod 1) eller `UNAVAILABLE` (exitkod 2). Med `--skip-swift` blir det `PARTIAL`, och då är Swift inte kontrollerat. Med `--skip-control` hoppar grinden över kontrollpanelen (`control/`), kräver bara Rust 1.88 och blir också `PARTIAL`. På Windows hoppar den över gatewayen, kontrollpanelen och Pianissimo och blir alltid `PARTIAL`; kör deras egna tester för sig. Med `--skip-control` kör CI `cargo clippy --locked --manifest-path control/Cargo.toml --workspace --all-targets -- -D warnings` och `cargo test --locked --manifest-path control/Cargo.toml --workspace` i ett eget, parallellt jobb. `verification.json` i loggkatalogen anger commit, verktygsversioner och vilka grindar som körts; iOS och riktig modelltrafik står alltid som `NOT RUN`.

iOS-koden kontrolleras bara av workflowen Bygg Mio IPA: Release-bygge, kontroll av IPA:n och XCTest vid varje pull request och vid varje push till `main` som rör appen, och dessutom UI-prov och concurrencydiagnostik varje natt, på `v*`-taggar och vid manuella körningar med `uitester` och `diagnostik`. En grön push-körning betyder alltså inte att UI-proven har körts för den commiten. På en Mac med Rust går concurrencydiagnostiken att köra direkt med `cargo run --locked --manifest-path tools/Cargo.toml -- concurrency --native --log /tmp/mio-native-concurrency.log`.

Loggar får bara innehålla textfri diagnostik: aldrig källtext, frågor, svar, ljud, tokens, fulla adresser eller exporter.
