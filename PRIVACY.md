# Privacy

[Română](#confidențialitate)

RimiMail is a mail program that runs on your computer. It has no server of its own, no RimiMail account to create, no ads
and no usage statistics. The people who make RimiMail do not receive your messages, addresses, passwords or anything else
about you.

**What stays on your computer**

- **Messages, accounts, rules, drafts and settings** are kept in your user folder. RimiMail does not encrypt them: anyone
  who can open your user folder can read them. After some updates, a copy of the message database is kept next to it for
  about two weeks.
- **Attachments you open or save** also stay in RimiMail's cache, not encrypted, until the next time RimiMail starts.
- **Passwords**, and the sign-in tokens from Microsoft or Google, are kept in the system keyring. The Flatpak package
  usually keeps them in an encrypted file of its own, locked with a key from the system.
- **Notifications** give your desktop the sender, the subject, the beginning of new messages and any verification code
  found in them, and the menu of the top bar icon shows senders and subjects. You can hide these details in Settings,
  Behavior. A code you copy goes to the system clipboard, where other programs can read it.

**When you remove an account**

- Its messages, its drafts and its password or sign-in token are deleted from the computer. Drafts exist only there, so
  they are lost. Files you saved yourself stay where you saved them, and rules made for all accounts stay too.
- The messages on the mail server stay as they are.
- The permission you gave or the app password you created at your provider remains valid until you withdraw it there.
- Uninstalling RimiMail does not delete your data. Remove your accounts in RimiMail first.

**Who RimiMail talks to**

- **Your mail provider** (for example Gmail, iCloud, Yahoo, Outlook or your own server), over an encrypted connection, to
  read, search, organise and send your mail.
- **Microsoft or Google**, only if your copy of RimiMail offers sign-in through the browser and you use it. You type your
  password on their page, and RimiMail never sees it. RimiMail receives full access to the mail in that account, to read,
  send, move and delete it, and renews that access from time to time. It does not ask for contacts, calendar or files. You
  can withdraw the permission from your Microsoft or Google account; for a work or school account, your administrator may
  have to do it.
- **The servers named in a message**, for its pictures, fonts and styles. They may belong to the sender or to other
  companies. They see your IP address and can tell that you opened the message. By default these load as soon as the
  message is shown, except in Junk, where RimiMail asks. In Settings, Behavior, Remote images, you can choose to be asked
  every time. RimiMail leaves out tiny or hidden images, which are usually there only for tracking, but any other picture
  can track you too.
- **GitHub**, at most once a day, to find out the newest version of RimiMail. The request does not contain your name, your
  address or your version, but GitHub sees your IP address, as with any page. You can turn it off in Settings, Behavior.
- **AI programs** on your computer, such as Claude, only if you choose accounts for them in Settings, Behavior, AI programs.
  RimiMail sends them nothing over the internet: the program asks RimiMail and reads the messages of those accounts, with
  the names and addresses of the accounts and the names of their folders and attachments, but not what is inside the
  attachments. Through RimiMail it cannot send, delete or change anything.
  - What it reads usually goes to the company that makes it, under that company's rules. Turning access off does not take
    back what was already read. A message can try to trick an AI program.
  - RimiMail leaves out drafts, the Junk and Trash folders it recognises, the full addresses of links and the messages in
    which it finds a verification code. It can miss some codes, and Gmail drafts can still appear through "All Mail".
  - Choosing accounts does not stop a program that opens your files directly.
  - About this reading, RimiMail remembers only when it last happened. Messages downloaded for it may stay on your computer.

Links, unsubscribe pages and "View in browser" open in your browser, only when you choose them. "View in browser" also
loads the pictures in the message. RimiMail does not use the proxy from the system settings.

Your provider, Microsoft, Google and GitHub have their own privacy policies.

**Questions**: [open an issue](https://github.com/MortyNiners/RimiMail/issues). Issues are public, so do not put personal
data in them. Changes to this page can be seen in its history.

---

# Confidențialitate

RimiMail e un program de mail care rulează pe calculatorul tău. Nu are server propriu, nu îți cere să faci un cont
RimiMail, nu are reclame și nu strânge statistici. Cei care fac RimiMail nu primesc mesajele, adresele, parolele sau
altceva despre tine.

**Ce rămâne pe calculatorul tău**

- **Mesajele, conturile, regulile, ciornele și setările** stau în dosarul tău de utilizator. RimiMail nu le criptează:
  cine poate deschide dosarul tău le poate citi. După unele actualizări, lângă baza de date cu mesaje rămâne o copie a ei,
  cam două săptămâni.
- **Atașamentele pe care le deschizi sau le salvezi** stau și în memoria temporară a RimiMail, necriptate, până la
  următoarea lui pornire.
- **Parolele** și jetoanele de conectare de la Microsoft sau Google stau în inelul de chei al sistemului. Pachetul Flatpak
  le ține de obicei într-un fișier criptat al lui, încuiat cu o cheie dată de sistem.
- **Notificările** dau sistemului expeditorul, subiectul, începutul mesajelor noi și codul de verificare găsit în ele, iar
  meniul iconiței din bara de sus arată expeditori și subiecte. Aceste detalii se pot ascunde din Setări, Comportament. Un
  cod copiat ajunge în clipboardul sistemului, de unde îl pot citi și alte programe.

**Când scoți un cont**

- Mesajele, ciornele și parola sau jetonul lui de conectare se șterg de pe calculator. Ciornele există doar acolo, deci se
  pierd. Fișierele salvate de tine rămân unde le-ai pus, iar regulile făcute pentru toate conturile rămân și ele.
- Mesajele de pe server rămân cum sunt.
- Permisiunea dată sau parola de aplicație creată la furnizor rămâne valabilă până o retragi de acolo.
- Dezinstalarea RimiMail nu îți șterge datele. Scoate întâi conturile din RimiMail.

**Cu cine vorbește RimiMail**

- **Furnizorul tău de mail** (de exemplu Gmail, iCloud, Yahoo, Outlook sau serverul tău), prin conexiune criptată, ca să
  citească, să caute, să ordoneze și să trimită mailurile tale.
- **Microsoft sau Google**, doar dacă RimiMail-ul tău oferă conectarea prin browser și o folosești. Parola o scrii pe
  pagina lor, iar RimiMail nu o vede niciodată. RimiMail primește acces complet la mailurile din acel cont, ca să le
  citească, să le trimită, să le mute și să le șteargă, și reînnoiește accesul din când în când. Nu cere contactele,
  calendarul sau fișierele. Permisiunea se retrage din contul Microsoft sau Google; la un cont de serviciu sau de școală,
  poate fi nevoie să o facă administratorul.
- **Serverele indicate în mesaj**, pentru imaginile, fonturile și stilurile lui. Pot fi ale expeditorului sau ale altor
  firme. Ele văd adresa ta IP și pot afla că ai deschis mesajul. Implicit, acestea se încarcă imediat ce mesajul apare pe
  ecran, în afară de Spam, unde RimiMail întreabă. În Setări, Comportament, Imagini din internet, poți alege să fii
  întrebat de fiecare dată. RimiMail lasă deoparte imaginile minuscule sau ascunse, puse de obicei doar pentru urmărire,
  dar orice altă imagine te poate urmări la fel.
- **GitHub**, cel mult o dată pe zi, ca să afle ultima versiune de RimiMail. Cererea nu conține numele, adresa sau
  versiunea ta, dar GitHub vede adresa IP, ca la orice pagină. Se oprește din Setări, Comportament.
- **Programele de AI** de pe calculatorul tău, de exemplu Claude, doar dacă alegi conturi pentru ele în Setări,
  Comportament, Programe de AI. RimiMail nu le trimite nimic prin internet: programul întreabă RimiMail și citește mesajele
  acelor conturi, cu numele și adresele conturilor și cu numele dosarelor și ale atașamentelor, dar nu și ce e în
  atașamente. Prin RimiMail nu poate trimite, șterge sau schimba nimic.
  - Ce citește ajunge de obicei la firma care îl face, după regulile ei. Oprirea accesului nu aduce înapoi ce s-a citit. Un
    mesaj poate încerca să păcălească un program de AI.
  - RimiMail lasă deoparte ciornele, dosarele Spam și Coș pe care le recunoaște, adresele întregi ale linkurilor și
    mesajele în care găsește un cod de verificare. Îi pot scăpa unele coduri, iar ciornele din Gmail pot apărea totuși prin
    „Toate mesajele”.
  - Alegerea conturilor nu oprește un program care citește direct fișierele tale.
  - Despre aceste citiri, RimiMail ține minte doar când a fost ultima. Mesajele descărcate pentru ele pot rămâne pe
    calculator.

Linkurile, paginile de dezabonare și „Vezi în browser” se deschid în browserul tău, doar când le alegi. „Vezi în browser”
încarcă și imaginile din mesaj. RimiMail nu folosește proxy-ul din setările sistemului.

Furnizorul tău, Microsoft, Google și GitHub au propriile politici de confidențialitate.

**Întrebări**: [deschide o discuție](https://github.com/MortyNiners/RimiMail/issues). Discuțiile sunt publice, deci nu pune
date personale în ele. Schimbările acestei pagini se văd în istoricul ei.
