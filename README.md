<p align="center">
  <img src="data/icons/png/rimimail-128.png" width="96" alt="">
</p>

<h1 align="center">RimiMail</h1>

<p align="center">Client de email mic și rapid pentru Linux: toate adresele tale, într-un singur loc liniștit.</p>

![RimiMail, tema întunecată: panoul din care se alege felul listei](screenshots/intunecat.png)

RimiMail is a small, fast email client for Linux, written in Rust with GTK 4 and libadwaita. The interface
is available in 17 languages and follows the system language.

## Ce face

- **Mai multe conturi**: Gmail, iCloud, Yahoo sau orice server IMAP, împreună sau pe rând.
- **Inbox în trei feluri**: simplu, pe zile; în carduri; sau inteligent, cu mesajele de la oameni întâi, iar
  notificările și newsletterele strânse în grupuri.
- **Mesaje HTML așa cum au fost trimise**, fără cod și fără cookie-uri; pixelii de urmărire cunoscuți nu se încarcă.
  Celelalte imagini din internet vin singure și îi pot arăta expeditorului că ai deschis mesajul; în Setări,
  Comportament se poate alege să fie cerute de fiecare dată.
- **Deschidere imediată**: mesajele noi și vecinele celui citit sunt descărcate înainte de clic, fără să fie marcate
  citite.
- **Triere rapidă**: arhivare, mutare, amânare, spam, mai multe mesaje deodată, tragere pe un dosar, toate cu
  „Anulează”.
- **Reguli simple** pentru mesajele noi: după expeditor sau subiect, le mută, le arhivează, le marchează citite sau le
  pune o stea. Lucrează cât RimiMail e pornit și nu șterg nimic.
- **Căutare și filtre**, într-un dosar sau în toate, inclusiv în mesajele vechi rămase doar pe server.
- **Invitații din calendar**: evenimentul apare deasupra mesajului, cu răspuns dintr-un clic și deschidere în aplicația
  ta de calendar.
- **Coduri de verificare**: notificarea unui mesaj cu un astfel de cod are un buton care îl copiază, fără să se deschidă
  fereastra.
- **Programe de AI**: Claude și altele de pe acest calculator pot citi mesajele din conturile alese de tine. Oprit la
  început; prin RimiMail nu pot trimite, șterge sau schimba nimic.
- **Scriere** cu atașamente, semnătură pe cont, ciorne și câteva secunde în care un mesaj trimis se mai poate opri.
- **Integrat în sistem**: notificări, iconiță în bara de sus, pornire odată cu sesiunea, linkuri `mailto:`.
- **Accesibil**: merge doar din taste, cu cititor de ecran, cu text mare, cu contrast mare și cu degetul.
- **În 17 limbi**: română, engleză, germană, spaniolă, franceză, italiană, portugheză (Brazilia), neerlandeză, poloneză,
  cehă, suedeză, turcă, rusă, ucraineană, chineză simplificată, japoneză și coreeană.
- **Parolele stau în inelul de chei al sistemului**, iar mesajele doar pe calculatorul tău.

![RimiMail, tema luminoasă: inboxul în carduri](screenshots/luminos.png)

## Instalare

Pachetele gata făcute sunt la **[ultima versiune](https://github.com/MortyNiners/RimiMail/releases/latest)**, pentru
calculatoare x86_64. Descarcă-l pe cel potrivit, apoi rulează comanda în dosarul în care l-ai descărcat.

**Ubuntu 26.04 sau mai nou**: fișierul `.deb`

```bash
sudo apt install ./rimimail_*_amd64.deb
```

**Arch Linux**: fișierul `.pkg.tar.zst`

```bash
sudo pacman -U rimimail-*-x86_64.pkg.tar.zst
```

**Orice altă distribuție, cu Flatpak**: fișierul `.flatpak`

```bash
flatpak install --user ./rimimail-*-x86_64.flatpak
```

Bibliotecile GNOME de care are nevoie vin de pe Flathub. Datele lui stau separat, în
`~/.var/app/io.github.mortyniners.RimiMail/`, deci conturile și setările dintr-un alt pachet nu se văd aici și trebuie
adăugate din nou. Tot acolo stau parolele, criptate cu o cheie primită de la sistem; doar unde sistemul nu dă o astfel de
cheie rămân în inelul lui de chei. Folosește un singur pachet odată.

RimiMail apare apoi în meniul de aplicații. Pachetele nu se înnoiesc singure: o dată pe zi, RimiMail întreabă GitHub care
e ultima versiune și o anunță cu un rând discret, fără să descarce nimic. Nu trimite nici versiunea ta, nici altceva
despre tine; GitHub vede, ca la orice pagină, adresa IP. Se oprește din Setări, Comportament.

## Compilare

Este nevoie de [Rust](https://rustup.rs) 1.98, libadwaita 1.7, WebKitGTK 6.0 (2.50) și Pango 1.56 sau mai noi: Ubuntu
26.04, Arch Linux sau o altă distribuție la fel de nouă.

### Pachet pentru Ubuntu

```bash
sudo apt install build-essential cmake pkg-config python3 libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev libsqlite3-dev
packaging/ubuntu/build.sh
sudo apt install ./dist/rimimail_*.deb
```

### Pachet pentru Arch Linux

```bash
packaging/arch/build.sh
sudo pacman -U dist/arch/rimimail-*.pkg.tar.zst
```

Pe altă distribuție, același script construiește pachetul într-un container Docker.

### Pachet Flatpak

E nevoie de `flatpak-builder` și de GNOME 51 de pe Flathub:

```bash
flatpak install flathub org.gnome.Platform//51 org.gnome.Sdk//51
packaging/flatpak/build.sh
```

### Fără pachet

```bash
cargo run --release            # aplicația
cargo run --release -- --demo  # conturi și mesaje inventate, fără internet
```

Pornită așa, aplicația își scrie singură intrarea din meniu, pentru utilizatorul curent. Dacă muți programul, rulează
`--install` din locul nou. Dacă treci la pachet, închide copia veche cu `Ctrl+Q` și rulează o dată
`rimimail --install`: intrarea din meniu trece la pachet.

Un pachet înnoit de un magazin sau de o distribuție se compilează cu `RIMIMAIL_UPDATES=off`, ca să nu mai anunțe el
versiunile noi.

### Conectarea prin browser

Conturile Outlook și „Conectează-te cu Google” apar doar dacă programul e compilat cu identificatorul primit la
înscrierea aplicației la Microsoft, respectiv la Google:

```bash
RIMIMAIL_MICROSOFT_ID=… RIMIMAIL_GOOGLE_ID=… cargo build --release
```

`RIMIMAIL_GOOGLE_SECRET` e nevoie doar dacă Google îl cere. Fără ele, Gmail merge cu o parolă de aplicație.

## Conturi

Gmail, iCloud și Yahoo cer o **parolă de aplicație**, nu parola obișnuită; fereastra de adăugare a contului arată unde
se creează. Alte servere au nevoie de IMAP prin TLS și de SMTP cu TLS sau STARTTLS. Pachetele gata făcute nu merg încă
cu Outlook.

## Programe de AI

În Setări, Comportament, Programe de AI alegi conturile din care pot citi programele de AI de pe calculator. La început nu
e ales niciunul. Prin RimiMail pot căuta și citi mesaje, dar nu pot trimite, șterge sau schimba nimic, iar din atașamente
află doar numele, felul și mărimea.

După ce alegi un cont, apar și butoanele de conectare:

- **Claude pentru calculator**: „Conectează”, apoi confirmi instalarea în fereastra lui.
- **Alt program**: „Copiază” ia configurația MCP, pe care o lipești în setările lui.

Claude Code și Codex se conectează și din terminal:

```bash
claude mcp add --scope user rimimail -- /usr/bin/rimimail --mcp
codex mcp add rimimail -- /usr/bin/rimimail --mcp
```

La Flatpak, în loc de `/usr/bin/rimimail` se scrie
`flatpak run --die-with-parent --command=rimimail io.github.mortyniners.RimiMail`, iar la Codex se pune și
`--env DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u)/bus` înainte de `--`.

- Se caută doar în mesajele descărcate. Dacă textul unui mesaj nu e încă pe calculator, RimiMail trebuie să fie pornit ca
  să îl aducă.
- Nu merge cu Claude sau ChatGPT din browser ori de pe telefon.
- Ce citesc programele de AI ajunge de obicei la firma care le face. Un mesaj poate încerca să le păcălească, deci
  verifică ce fac după ce îl citesc. Ce nu primesc de la RimiMail scrie la [Confidențialitate](PRIVACY.md#confidențialitate).

## Taste

Lista completă se deschide cu `?`.

| Tastă | | Tastă | |
|---|---|---|---|
| `J` `K` sau `↓` `↑` | următorul, cel dinainte | `E` | arhivează |
| `Enter` | deschide în fereastra lui | `Delete` | șterge |
| `/` sau `Ctrl+F` | caută | `U` | citit sau necitit |
| `N` | mesaj nou | `S` | stea |
| `R` `A` `F` | răspunde, tuturor, redirecționează | `M` | mută în… |
| `Ctrl+Enter` | trimite | `B` | amână |
| `X` | bifează | `!` | spam |
| `G` | alt fel de listă în Inbox | `Ctrl+Z` | anulează |
| `F6` | dosare, listă, mesaj | `Ctrl+Q` | oprește aplicația |
| `Ctrl+W` | închide fereastra | | |

## Unde stau datele

| Loc | Ce conține |
|---|---|
| `~/.local/share/rimimail/` | mesajele descărcate, ciornele și ora ultimei citiri de către un program de AI |
| `~/.config/rimimail/` | setările |
| `~/.cache/rimimail/` | fonturile, atașamentele deschise și fișierul care conectează Claude |
| inelul de chei al sistemului | parolele și conectările prin browser (la Flatpak, vezi [Instalare](#instalare)) |

## Pentru cine vrea să schimbe ceva

`cargo test` rulează testele; niciunul nu are nevoie de internet sau de un cont.

`cargo run -- --mcp --demo` răspunde ca unui program de AI, prin intrarea și ieșirea standard, cu mesaje inventate.

`scripts/check.sh` verifică tot, de rulat înainte de un pull request: clippy, testele, traducerile și fișierele pentru
sistem. Cu `scripts/check.sh --install-hook`, o singură dată, `git push` verifică singur ce trimite.

| Fișier | Rol |
|---|---|
| `src/engine.rs`, `src/imap.rs`, `src/smtp.rs` | sincronizarea și protocoalele |
| `src/engine/search.rs` | căutarea pe server, pe o conexiune a ei |
| `src/oauth.rs`, `src/login.rs` | conectarea prin browser și ce se arată serverului: parolă sau jeton |
| `src/web.rs`, `src/update.rs` | cererile HTTPS și anunțul versiunilor noi |
| `src/store.rs`, `src/schema*.sql` | baza de date SQLite și căutarea |
| `src/faithful.rs`, `src/rich.rs` | mesajele HTML, curățate de tot ce rulează sau urmărește |
| `src/kinds.rs` | de la cine e un mesaj: om, notificare sau newsletter |
| `src/rules.rs` | regulile pentru mesajele noi |
| `src/codes.rs`, `data/codes.txt` | codul de verificare dintr-un mesaj, după cuvintele din jurul lui |
| `src/invite.rs` | invitațiile din calendar: citirea și răspunsul |
| `src/ai/` | ce pot citi programele de AI, prin protocolul MCP (`rimimail --mcp`) |
| `src/i18n.rs`, `data/po/` | traducerile; textele noi se scriu în română, apoi `UPDATE_PO=1 cargo test i18n` |
| `src/ui/` | interfața; citește din baza de date și trimite comenzi motorului |
| `src/ui/glass.rs` | sticla: un singur material pentru panouri, meniuri și butoane |
| `data/style.css` | culorile și mărimile, pe ambele teme |

## Confidențialitate și termeni

RimiMail nu are server propriu și nu strânge date. Pe larg: [Confidențialitate](PRIVACY.md#confidențialitate) și
[Termeni](TERMS.md#termeni).

## Licență

RimiMail este software liber, sub [GPL-3.0 sau mai nouă](LICENSE). Include fontul
[Inter](https://github.com/rsms/inter) (SIL OFL 1.1) și iconițele [Lucide](https://github.com/lucide-icons/lucide)
(ISC); textele licențelor sunt în `data/licenses/`.
