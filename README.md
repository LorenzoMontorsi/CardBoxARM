<div align="center">

<img src="docs/img/logo.svg" width="110" alt="">

# CardBox ARM

**ARM64 virtual machines on Macs with Apple Silicon, written in Rust.**<br>
Linux and Windows 11 in a window on your Mac, at full speed.<br>
Systems for PCs (x86 and x64) too, translated.

<sub><a href="#%EF%B8%8F-download--scarica">Download</a> · <a href="#english">English</a> · <a href="#italiano">Italiano</a> · <a href="firmware/README.md">Firmware</a> · <a href="https://github.com/LorenzoMontorsi/CardBox">CardBox for Intel / per Intel</a></sub>

<img src="docs/img/fedora.png" width="820" alt="Fedora in a CardBox ARM window">

</div>

> **Do you have an Intel processor?** This version is only for Apple Silicon (M1 and later): use [**CardBox**](https://github.com/LorenzoMontorsi/CardBox) instead.
>
> **Hai un processore Intel?** Questa versione è solo per Apple Silicon (M1 e successivi): usa invece [**CardBox**](https://github.com/LorenzoMontorsi/CardBox).

## ⬇️ Download / Scarica

**EN —** Grab the latest build from the [**v0.4.2 release**](https://github.com/LorenzoMontorsi/CardBoxARM/releases/latest). The Guest Additions are inside the app: there is nothing else to download, apart from the ISO of the system you want.

**IT —** Scarica l'ultima build dalla [**release v0.4.2**](https://github.com/LorenzoMontorsi/CardBoxARM/releases/latest). Le Guest Additions sono già dentro l'app: non serve scaricare altro, a parte la ISO del sistema che vuoi.

| Platform / Piattaforma | File | Install / Installazione |
|---|---|---|
| Mac, Apple Silicon, macOS 15+ | `ARM_x86_x64.dmg` | open it and drag *CardBox ARM* onto Applications / aprilo e trascina *CardBox ARM* su Applicazioni |

- **Not signed with a paid certificate / Non firmato con un certificato a pagamento** — macOS stops it the first time: *System Settings → Privacy & Security → Open Anyway* / la prima volta macOS lo blocca: *Impostazioni di Sistema → Privacy e sicurezza → Apri comunque*.

---

# English

## Features

<table>
<tr>
<td width="33%" valign="top"><h3>⚡ Fast</h3>Hardware acceleration with Apple's Hypervisor.framework, up to 8 processors.</td>
<td width="33%" valign="top"><h3>🔒 Windows 11 ready</h3>UEFI, Secure Boot and TPM 2.0. It installs with no tricks and no extra drivers.</td>
<td width="33%" valign="top"><h3>🐧 Linux</h3>Virtio disk, network and screen, which Linux knows already.</td>
</tr>
<tr>
<td valign="top"><h3>📸 Snapshots and clones</h3>Of machines that are off, without copying the disks for a snapshot.</td>
<td valign="top"><h3>🌐 Networking</h3>NAT, with no administrator rights.</td>
<td valign="top"><h3>🔊 Audio</h3>Output and, if you allow it, the microphone.</td>
</tr>
<tr>
<td valign="top"><h3>🪟 Separate window</h3>Close the window and the machine goes on; open it again when you like.</td>
<td valign="top"><h3>⌨️ Serial console</h3>In the manager, next to the settings.</td>
<td valign="top"><h3>🖥️ Command line</h3>The same machines, without the manager.</td>
</tr>
<tr>
<td valign="top"><h3>📁 Shared folders</h3>Folders of the Mac in the machine, read-only if you like.</td>
<td valign="top"><h3>📋 Shared clipboard</h3>Text and pictures, both ways or only one.</td>
<td valign="top"><h3>🫳 Drag and drop</h3>Drop files of the Mac on the window: they land in the machine.</td>
</tr>
<tr>
<td valign="top" colspan="3"><h3>💾 Systems for PCs, 32 and 64 bits</h3>Windows Vista to 11, ReactOS and Linux for x86 and x64. Their processors are translated to ARM64 while they run, so these machines are slower than the ARM ones.</td>
</tr>
</table>

<table>
<tr>
<td width="50%"><img src="docs/img/manager.png" alt="CardBox ARM manager: the details of a machine"></td>
<td width="50%"><img src="docs/img/windows11.jpg" alt="The desktop of Windows 11 for ARM"></td>
</tr>
<tr>
<td align="center"><sub>The manager</sub></td>
<td align="center"><sub>Windows 11 for ARM</sub></td>
</tr>
</table>

## Getting started

1. **Create** a machine with *New*: choose the system, its ISO, memory and disk. For a system of PCs tick *The operating system is 32 or 64 bit (x86 or x64)*; without the tick the ISO must be for ARM64.
2. **Start** it with *Start* and install the system in the window.
3. **Eject** the ISO in the settings once the system is installed.
4. **Guest Additions**, for shared folders, clipboard and dropped files: with the machine off, press *Guest Additions* in the settings, under *CD/DVD*, and *Turn on the clipboard* if you want to copy and paste; then start it.
   - **Windows:** open the CD, double-click `Installa.cmd`, then restart. The folders are in drive `Z:`, and dropped files in *Downloads*. The drivers are signed by Microsoft: no test mode.
   - **Linux:** run `sudo sh linux/installa.sh` from the CD, then log out and in. The folders are in `/media/cardbox`.

**Suspend** (x86 and x64 machines) saves what the machine is doing and turns it off: *Resume* goes on from there, with the programs still open. With the Guest Additions of 0.4.2 or later the clock is right again at once; without them it stays behind by the time spent suspended, until the system synchronizes with the Internet.

The interface speaks English and Italian: it starts in the language of the Mac, and you can change it at the bottom right.


**Updates:** at the start the manager asks GitHub whether there is a new version, and says so at the bottom right. One click downloads it, checks its SHA-256 and installs it. Nothing about you or your machines is sent, and you can turn the check off there.

<details>
<summary><b>Building from source</b></summary>

With [Rust](https://rustup.rs) installed:

```sh
git clone https://github.com/LorenzoMontorsi/CardBoxARM.git
cd CardBoxARM
scripts/build-dmg.sh   # dist/ARM_x86_x64.dmg
scripts/check.sh       # all the checks
```

</details>

<details>
<summary><b>Command line</b></summary>

The program is inside the app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

```sh
cardbox_arm create Debian --memory 2048 --cpus 2 --disk-size 25600 --iso debian-arm64.iso
cardbox_arm create Win11 --windows --memory 4096 --cpus 4 --disk-size 65536 --iso win11-arm64.iso
cardbox_arm create Win7 --x86 windows7 --memory 2048 --cpus 4 --disk-size 40960 --iso win7.iso
cardbox_arm start Debian      # the serial console is here; Ctrl-] powers off
cardbox_arm view Debian       # opens the window
cardbox_arm suspend Win7      # start goes on from there; discard forgets it
cardbox_arm share Debian ~/Documents --read-only
cardbox_arm clipboard Debian both
cardbox_arm cdrom Debian --additions   # the CD of the Guest Additions
```

</details>

<details>
<summary><b>Where the machine files live</b></summary>

In `~/CardBox ARM VMs`. Change the folder with `--home` or the `CARDBOX_ARM_HOME` variable.

</details>

## Where it runs

| Computer | Runs via | Status |
|---|---|:---:|
| Mac with Apple Silicon | Hypervisor.framework | ✅ |
| Mac, Windows or Linux on Intel/AMD | see [CardBox](https://github.com/LorenzoMontorsi/CardBox) | — |

Tested on an M2 only.

**Tested as guests, ARM:** Windows 11 Pro for ARM, Debian 13, Fedora 45 (Xfce).

**Tested as guests, x86 and x64:** Windows Vista (32 bits), Windows 7 (32 and 64 bits), Windows 8 and 8.1 (64 bits), Windows 10 (32 bits), Windows 11 (64 bits), ReactOS 0.4.26 (32 bits), Linux Mint 27 and Debian 13 KDE (64 bits). The Guest Additions were tried on Windows 7, 8, 8.1, 10 and 11 and on Debian; there are none for Windows Vista and ReactOS.

**Not there yet:** bridged network, suspending ARM machines, dragging files from the machine to the Mac. The screen of Linux follows the window; the one of Windows for ARM stays at 800x600 until you install the Guest Additions, then you choose the size in its settings, up to 1920x1200. There is no graphics acceleration. "Power off" pulls the plug: shut the system down from inside when you can.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), your choice. The firmware (edk2, SeaBIOS) and the Guest Additions (virtio-win, spice-vdagent, WinFsp) have their own licenses: details in [firmware](firmware/README.md) and in the two folders of the Guest Additions, [ARM](guest-additions/README.md) and [PC](guest-additions-pc/README.md).

---

# Italiano

## Funzioni

<table>
<tr>
<td width="33%" valign="top"><h3>⚡ Veloce</h3>Accelerazione hardware con Hypervisor.framework di Apple, fino a 8 processori.</td>
<td width="33%" valign="top"><h3>🔒 Pronto per Windows 11</h3>UEFI, Secure Boot e TPM 2.0. Si installa senza trucchi e senza driver aggiuntivi.</td>
<td width="33%" valign="top"><h3>🐧 Linux</h3>Disco, rete e schermo virtio, che Linux conosce già.</td>
</tr>
<tr>
<td valign="top"><h3>📸 Snapshot e cloni</h3>A macchina spenta; gli snapshot non copiano i dischi.</td>
<td valign="top"><h3>🌐 Rete</h3>NAT, senza permessi di amministratore.</td>
<td valign="top"><h3>🔊 Audio</h3>Uscita e, se lo permetti, microfono.</td>
</tr>
<tr>
<td valign="top"><h3>🪟 Finestra separata</h3>Chiudi la finestra e la macchina va avanti; la riapri quando vuoi.</td>
<td valign="top"><h3>⌨️ Console seriale</h3>Nel manager, accanto alle impostazioni.</td>
<td valign="top"><h3>🖥️ Riga di comando</h3>Le stesse macchine, senza il manager.</td>
</tr>
<tr>
<td valign="top"><h3>📁 Cartelle condivise</h3>Cartelle del Mac nella macchina, anche in sola lettura.</td>
<td valign="top"><h3>📋 Appunti condivisi</h3>Testo e immagini, nei due sensi o in uno solo.</td>
<td valign="top"><h3>🫳 Trascinamento</h3>Lascia i file del Mac sulla finestra: arrivano nella macchina.</td>
</tr>
<tr>
<td valign="top" colspan="3"><h3>💾 Sistemi per PC, a 32 e 64 bit</h3>Windows da Vista a 11, ReactOS e Linux per x86 e x64. I loro processori sono tradotti in ARM64 mentre girano, quindi queste macchine sono più lente di quelle ARM.</td>
</tr>
</table>

<table>
<tr>
<td width="50%"><img src="docs/img/manager.png" alt="Il manager di CardBox ARM: i dettagli di una macchina"></td>
<td width="50%"><img src="docs/img/windows11.jpg" alt="Il desktop di Windows 11 per ARM"></td>
</tr>
<tr>
<td align="center"><sub>Il manager</sub></td>
<td align="center"><sub>Windows 11 per ARM</sub></td>
</tr>
</table>

## Per iniziare

1. **Crea** una macchina con *Nuova*: scegli il sistema, la sua ISO, memoria e disco. Per un sistema per PC spunta *Il sistema operativo è a 32 o 64 bit (x86 o x64)*; senza la spunta la ISO deve essere per ARM64.
2. **Avvia** e installa il sistema nella finestra.
3. **Espelli** la ISO dalle impostazioni, a sistema installato.
4. **Guest Additions**, per cartelle, appunti e file trascinati: a macchina spenta premi *Guest Additions* nelle impostazioni, alla voce *CD/DVD*, e *Attiva gli appunti* se vuoi il copia e incolla; poi avviala.
   - **Windows:** apri il CD, fai doppio clic su `Installa.cmd` e poi riavvia. Le cartelle sono nell'unità `Z:`, i file trascinati in *Download*. I driver sono firmati da Microsoft: niente modalità test.
   - **Linux:** lancia `sudo sh linux/installa.sh` dal CD, poi esci e rientra nella sessione. Le cartelle sono in `/media/cardbox`.

**Sospendi** (macchine x86 e x64) salva quello che la macchina sta facendo e la spegne: con *Riprendi* riparte da lì, con i programmi ancora aperti. Con le Guest Additions della 0.4.2 o successive l'orologio torna subito giusto; senza, resta indietro del tempo passato in sospensione, finché il sistema non si sincronizza con Internet.

L'interfaccia è in italiano e in inglese: parte nella lingua del Mac, e la cambi in basso a destra.


**Aggiornamenti:** all'avvio il manager chiede a GitHub se c'è una nuova versione e lo dice in basso a destra. Con un clic la scarica, ne controlla lo SHA-256 e la installa. Non invia niente di te o delle tue macchine, e il controllo si disattiva da lì.

<details>
<summary><b>Compilare dai sorgenti</b></summary>

Con [Rust](https://rustup.rs) installato:

```sh
git clone https://github.com/LorenzoMontorsi/CardBoxARM.git
cd CardBoxARM
scripts/build-dmg.sh   # dist/ARM_x86_x64.dmg
scripts/check.sh       # tutti i controlli
```

</details>

<details>
<summary><b>Riga di comando</b></summary>

Il programma è dentro l'app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

```sh
cardbox_arm create Debian --memory 2048 --cpus 2 --disk-size 25600 --iso debian-arm64.iso
cardbox_arm create Win11 --windows --memory 4096 --cpus 4 --disk-size 65536 --iso win11-arm64.iso
cardbox_arm create Win7 --x86 windows7 --memory 2048 --cpus 4 --disk-size 40960 --iso win7.iso
cardbox_arm start Debian      # la console seriale è qui; Ctrl-] spegne
cardbox_arm view Debian       # apre la finestra
cardbox_arm suspend Win7      # start riparte da lì; discard lo dimentica
cardbox_arm share Debian ~/Documents --read-only
cardbox_arm clipboard Debian both
cardbox_arm cdrom Debian --additions   # il CD delle Guest Additions
```

</details>

<details>
<summary><b>Dove sono i file della macchina</b></summary>

In `~/CardBox ARM VMs`. Per cambiare cartella usa `--home` o la variabile `CARDBOX_ARM_HOME`.

</details>

## Dove funziona

| Computer | Esecuzione | Stato |
|---|---|:---:|
| Mac con Apple Silicon | Hypervisor.framework | ✅ |
| Mac, Windows o Linux su Intel/AMD | vedi [CardBox](https://github.com/LorenzoMontorsi/CardBox) | — |

Provato solo su un M2.

**Provati come sistemi ospiti, ARM:** Windows 11 Pro per ARM, Debian 13, Fedora 45 (Xfce).

**Provati come sistemi ospiti, x86 e x64:** Windows Vista (32 bit), Windows 7 (32 e 64 bit), Windows 8 e 8.1 (64 bit), Windows 10 (32 bit), Windows 11 (64 bit), ReactOS 0.4.26 (32 bit), Linux Mint 27 e Debian 13 KDE (64 bit). Le Guest Additions sono state provate su Windows 7, 8, 8.1, 10 e 11 e su Debian; per Windows Vista e ReactOS non ci sono.

**Cosa manca ancora:** rete con ponte, sospendere le macchine ARM, trascinare file dalla macchina al Mac. Lo schermo di Linux segue la finestra; quello di Windows per ARM resta a 800x600 finché non installi le Guest Additions, poi scegli la misura nelle sue impostazioni, fino a 1920x1200. Non c'è accelerazione grafica. «Spegni» stacca la spina: quando puoi, spegni il sistema dall'interno.

## Licenza

[MIT](LICENSE-MIT) oppure [Apache 2.0](LICENSE-APACHE), a scelta. Il firmware (edk2, SeaBIOS) e le Guest Additions (virtio-win, spice-vdagent, WinFsp) hanno le loro licenze: dettagli in [firmware](firmware/README.md) e nelle due cartelle delle Guest Additions, [ARM](guest-additions/README.md) e [PC](guest-additions-pc/README.md).
