# Guest Additions for PC systems

Content of the CD for the x86 and x64 systems that CardBox ARM translates; the one for ARM64
systems is in `guest-additions`. The crate `cardbox-additions` embeds the files and writes the
image. / Contenuto del CD per i sistemi x86 e x64 che CardBox ARM traduce; quello per i sistemi
ARM64 è in `guest-additions`. Il crate `cardbox-additions` incorpora i file e scrive l'immagine.

`Installa.cmd` looks for the packages by name and architecture, not by version: whatever is on the
disc is what gets installed. / `Installa.cmd` cerca i pacchetti per nome e architettura, non per
versione: si installa quello che c'è sul disco.

| Folder / Cartella | Project / Progetto | License / Licenza |
|---|---|---|
| `windows/w10-*`, `windows/w11-*` | [virtio-win](https://github.com/virtio-win/kvm-guest-drivers-windows) 0.1.302: NetKVM, viostor, vioserial, viogpudo, viofs | BSD-3-Clause |
| `windows/w7-*`, `windows/w8*` | virtio-win 0.1.173: NetKVM, viostor, vioserial | BSD-3-Clause |
| `windows/spice-vdagent-x64-0.13.0.msi` | [vd_agent, nefarius fork](https://github.com/nefarius/vd_agent) | GPL-2.0-or-later |
| `windows/before-10/spice-vdagent-x64-0.10.0.msi` | the same as below, for Windows 7, 8 and 8.1: the newer one needs the Universal CRT / lo stesso della riga sotto, per Windows 7, 8 e 8.1: quello nuovo vuole la Universal CRT | GPL-2.0-or-later |
| `windows/spice-vdagent-x86-0.10.0.msi` | [spice-vdagent for Windows](https://www.spice-space.org/), clipboard only / solo appunti | GPL-2.0-or-later |
| `windows/winfsp-2.2.26323.msi` | [WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp) | GPL-3.0 with a free-software exception |

The files come from [CardBox](https://github.com/LorenzoMontorsi/CardBox), original and
unmodified: signed drivers, no test mode. The sources of the agents are on the CD, as the GPL asks.
/ I file vengono da CardBox, originali e non modificati: driver firmati, niente modalità test. I
sorgenti degli agenti sono nel CD, come chiede la GPL.

```
36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19  winfsp-2.2.26323.msi
01ece947b86b83c7f777ef9548b4bc61cfd783d0bd2ed99160cdee77686b62de  spice-vdagent-x64-0.13.0.msi
db2779e2f746c1c7bb45d90203dde1691269a57b99bdf39afbe4aa391e04fced  spice-vdagent-x86-0.10.0.msi
77629435705bc27dd7d2525e9d2084f72dbab5fdbf310e812f91332fe18d00eb  before-10/spice-vdagent-x64-0.10.0.msi
ffea1c8254fa06d3ebb12059586b41feccb17f11ba787398f875baa1fba47fc3  vdagent-win-0.13.0.tar.xz
918be9638164212d1787f9a9107584c5445adc638e592ae9260ec0797b25020d  vdagent-win-0.10.0.tar.xz
```
