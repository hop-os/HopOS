//! De PCIe-kant van de Mac mini: de controller zelf opbrengen, de link van
//! de ethernet-poort, de DART in bypass, en de brug en het endpoint
//! configureren. Wat op elk ander HopOS-board de firmware al gedaan had.
//!
//! De keten (Go `apcie.go` en `pcie.go`, BEWEZEN 29-08 in een chain-boot:
//! 263 tunables, 2 van 3 poorten, endpoint 02:00.0 14e4:1682, tg3 LINK UP):
//!
//! 1. power-domein aan ([`crate::pmgr`]), tunables op AXI, RC en PHY;
//! 2. de PHY-klokken aanvragen, de PHY uit reset, de gedeelde referentieklok
//!    en het root complex starten;
//! 3. per poort de vaste schrijfacties van m1n1's T8122-tak, de poort-PHY,
//!    de poort uit reset, en de DesignWare-kern (snelheid, breedte);
//! 4. dan de link van poort 2 ([`link_up`]): PERST# loopt op dit silicium
//!    over een AP-GPIO (ADT `function-perst` = GPIO 165) en de training
//!    moet expliciet gestart (PORT_LTSSMCTL); dat is van Linux'
//!    `pcie-apple.c`, niet van m1n1, en met die twee is de link binnen 50 ms
//!    up;
//! 5. de DART van de poort in bypass (DART én DAPF: half bypassen is niet
//!    bypassen) en de RID aan stream 0, zodat een DMA-adres een fysiek adres
//!    is. Dezelfde vertrouwensafspraak als op elk HopOS-board: de NIC is van
//!    de kern, apps praten via de interne switch;
//! 6. busnummers en het prefetch-venster van de brug, en pas dán de BAR's.
//!    Zonder dat venster staat de link, is het endpoint zichtbaar, en leest
//!    élk BAR-adres all-ones (29-08).
//!
//! Meevaller: t8132 heeft geen fuse-programmering (`fuse_bits = NULL` vanaf
//! t8122); dat was de enige tabel die niet uit de boom te lezen was. Alle
//! vaste offsets komen letterlijk uit m1n1 `src/pcie.c`, tak
//! `APCIE_T8122` met type `APCIE_T8132`: ongedocumenteerd, dus ze staan er
//! zoals ze daar staan, in dezelfde volgorde.
//!
//! Op deze bus is een externe abort UITGESTELD: hij landt bij de
//! eerstvolgende toegang, niet bij de schrijf die hem veroorzaakte. Daarom
//! meldt elke stap zich vóór hij hem doet ([`step`]), met een barrière
//! (29-08: één verkeerd masker, `PCIE_LNKCAP2_SLS` van 7 in plaats van 6
//! bits, nam het hele blok onderuit, en pas de tik na elke schrijf wees het
//! aan).

use crate::chip::Eth;
use crate::fwinfo;
use crate::pmgr::{self, Pmgr};
use cpu::idle::now;
use cpu::println;
use dev::Pa;
use driver_pcie::{Bdf, Config, Ecam, Function, MmioWindow};
use fw::adt::{Adt, Node};

/// De ethernet-poort van deze chip ([`crate::chip::Eth`]). Op de M4,
/// allemaal GEMETEN:
///
/// - `ecam`: de ECAM van `/arm-io/apcie` (reg[0]; 32 KB per poort op bus 0);
/// - `mmio`: het 64-bit prefetch-venster, 512 MB, PCI-adres == CPU-adres
///   (de ADT-ranges: het 32-bit venster vertaalt, dit niet);
/// - `port`: device 2 op bus 0 (`pci-bridge2`, `lan-1gb`), en bus 2 erachter;
/// - `port_base`: het poortregisterblok (reg[7 + 8 * 2] van de apcie-node);
/// - `perst_pin`: de PERST#-GPIO van de poort (ADT `function-perst`);
/// - `dart`: de DART van de poort (`dart,t8110`);
/// - `gpio`: `/arm-io/gpio0` (`gpio,t8101`): één register per pin; DATA
///   bit 0, MODE 3:1. Alleen de onderste vier bits aanraken: de rest is de
///   pinconfig van iBoot, en die wissen maakt de pin dood (GEMETEN: 0x74a02
///   → 0x2).
static ETH: &Eth = &crate::chip::CHIP.eth;

/// Het poortnummer van de ethernet-poort.
#[must_use]
pub fn eth_port() -> u8 {
    ETH.port
}

// De poortregisters (Linux `pcie-apple.c`; m1n1 dezelfde).
const PORT_LTSSMCTL: u64 = 0x080;
const PORT_LINKSTS: u64 = 0x208;
const PORT_APPCLK: u64 = 0x800;
const PORT_STATUS: u64 = 0x804;
const PORT_PERST: u64 = 0x814;
/// Op deze generatie is DIT de poort-reset, niet 0x814.
const PORT_RESET_T602X: u64 = 0x82c;
/// RID → DART-stream op t602x/t8132 (niet de 0x828 van de oudere chips);
/// m1n1 nult hem en zet er nooit iets in.
const PORT_RID2SID: u64 = 0x3000;
const PORT_MSIMAP: u64 = 0x3800;
/// INTSTAT en INTMSK van de poort (Linux `pcie-apple.c`). INTSTAT is
/// alleen te lezen: een W1C-schrijf is hier een synchrone abort (ESR
/// 0x96000410, FAR 0x492028100, Go bundel 23/24, 19-09). Hoeft ook niet:
/// INTA is level en valt met de interrupt-mailbox van de tg3.
const PORT_INTSTAT: u64 = 0x100;
const PORT_INTMSK: u64 = 0x104;
/// INTA van een rootpoort is de vijfde lijn van zijn AIC-blok: het blok
/// begint op het woord van de poort in `/arm-io/apcie` "interrupts" (één
/// per poort, 1231, 1240, 1249 op de M4), INTA is + 4. GEMETEN door
/// aflevering op 19-09 (Go bundel 25: AIC 1253 voor poort 2), niet uit
/// documentatie.
pub const INTA: u32 = 4;
const RID2SID_VALID: u32 = 1 << 31;

// DART (Linux `apple-dart.c`): per stream een TCR. Bit 2 (DAPF-bypass) is
// op deze DART niet schrijfbaar (GEMETEN: 0x6 leest 0x2), maar m1n1 zet
// beide, en DMA op 1 TiB+ loopt.
const DART_TCR: u64 = 0x1000;
const DART_BYPASS: u32 = (1 << 1) | (1 << 2);
const DART_STREAMS: u64 = 16;

// De apcie-node van de M4 (m1n1 `regs_t8132`, BEWEZEN 29-08): config, RC,
// het PHY-blok, PHY-IP en AXI2AF; zeven gedeelde vensters vóór die van de
// poorten, de PHY op het PHY-blok + 0x8000.
const IDX_CONFIG: usize = 0;
const IDX_RC: usize = 1;
const IDX_PHY: usize = 2;
const IDX_PHY_IP: usize = 3;
const IDX_AXI: usize = 4;
const SHARED_REGS: usize = 7;
const PHY_OFF: u64 = 0x8000;
const PHY_CMN_OFF: u64 = 0x4000;
/// Wat de PHY_CTRL na de klok krijgt.
const PHY_RUN: u32 = 0x200;

/// De stroomdomeinen van de M6 op naam, ouders eerst: `clock-gates` en
/// `power-gates` van zijn apcie zijn leeg (ADT 29-11), de domeinen staan in
/// de PMGR als boom met deze twee bladeren; de bladeren aan zet de hele keten
/// aan (de OCLA's zijn debug en blijven uit).
const T8152_POWER: &[&str] = &["APCIE_GP_AUS5", "APCIE_ST0_AUS5"];

const PHY_CTRL: u64 = 0x000;
const PHY_CLK0REQ: u32 = 1 << 0;
const PHY_CLK1REQ: u32 = 1 << 1;
const PHY_CLK0ACK: u32 = 1 << 2;
const PHY_CLK1ACK: u32 = 1 << 3;
const PHY_RESET_T8132: u32 = 1 << 4;

// De DesignWare-kern in de config-space van de poort.
const DBI_RO_WR: u64 = 0x8bc;
const PORT_LINK_CTL: u64 = 0x710;
const PORT_LINK_MODE: u32 = 0x3f << 16;
const LINK_WIDTH_CTL: u64 = 0x80c;
const LINK_WIDTH: u32 = 0x1f << 8;
const SPEED_CHANGE: u32 = 1 << 17;
const CAP: u64 = 0x70;
const LNKCAP: u64 = 0x0c;
const LNKCAP_SLS: u32 = 0xf;
const LNKCAP_MLW: u32 = 0x3f << 4;
const LNKCAP2: u64 = 0x2c;
/// GENMASK(6,1): ZES bits. Zeven nam bit 7 (Crosslink) mee en daarmee het
/// hele registerblok (29-08).
const LNKCAP2_SLS: u32 = 0x3f << 1;
const LNKCTL2: u64 = 0x30;
const LNKCTL2_TLS: u16 = 0xf;

const _: () = {
    assert!(LNKCAP2_SLS == 0b0111_1110);
    assert!(PORT_RID2SID < PORT_MSIMAP);
    let e = &crate::chip::CHIP.eth;
    assert!(e.mmio.is_multiple_of(1 << 20) && e.mmio_size.is_power_of_two());
};

const MS: u64 = 1_000_000;

fn rmw(a: u64, clear: u32, set: u32) {
    let a = Pa(a);
    dev::write32(a, (dev::read32(a) & !clear) | set);
    dev::mb();
}

/// Wacht tot `(read32(a) & mask) == want`, hoogstens `ns` (m1n1 `poll32`).
fn poll(a: u64, mask: u32, want: u32, ns: u64) -> bool {
    dev::poll_until(now, ns, || dev::read32(Pa(a)) & mask == want)
}

/// Meldt de volgende stap en zet een barrière, zodat een uitgestelde abort
/// bij de stap landt die hem veroorzaakte.
fn step(args: core::fmt::Arguments<'_>) {
    dev::mb();
    println!("{args}");
}

/// Waarom de PCIe-kant niet opkwam.
pub type Why = &'static str;

/// Brengt de controller en zijn poorten op. Draait hij al (m1n1 deed het
/// onder de loader), dan blijft alles staan: de bring-up twee keer doen zou
/// een werkende link neerhalen. Geeft de bootregel. De M6 (`apcie,t8152`)
/// neemt zijn eigen weg ([`init_t8152`]).
pub fn init() -> Result<&'static str, Why> {
    let e = ETH;
    let root = dev::read32(Pa(e.ecam));
    if root != u32::MAX && root != 0 {
        return Ok("apcie: already up, left as the boot loader set it");
    }
    let t = fwinfo::adt().ok_or("no device tree")?;
    let chain = t.trace("/arm-io/apcie").ok_or("no /arm-io/apcie")?;
    let node = chain.node();
    if fwinfo::compatible(&t, node, "apcie,t8152") {
        return init_t8152(&t, &chain);
    }
    if !fwinfo::compatible(&t, node, "apcie,t8132") {
        return Err("apcie: not an apcie,t8132 or apcie,t8152");
    }
    let reg = |i: usize| t.reg_at(&chain, i).map_or(0, |r| r.0);
    let (config, rc, phy_ip, axi) = (reg(IDX_CONFIG), reg(IDX_RC), reg(IDX_PHY_IP), reg(IDX_AXI));
    let phy_blk = reg(IDX_PHY);
    if config == 0 || rc == 0 || phy_blk == 0 || phy_ip == 0 || axi == 0 {
        return Err("incomplete reg set on /arm-io/apcie");
    }
    let (phy, phy_cmn) = (phy_blk + PHY_OFF, phy_blk + PHY_CMN_OFF);
    let ports = t.u32(node, "#ports").unwrap_or(0) as usize;
    let nregs = t.prop(node, "reg").map_or(0, |r| r.len() / 16);
    if ports == 0 || nregs <= SHARED_REGS || !(nregs - SHARED_REGS).is_multiple_of(ports) {
        return Err("apcie: ports and reg windows do not divide");
    }
    let per_port = (nregs - SHARED_REGS) / ports;
    step(format_args!(
        "apcie: t8132 config {config:#x} rc {rc:#x} phy {phy:#x} phy-ip {phy_ip:#x} axi {axi:#x}, {ports} ports, {per_port} reg/port"
    ));

    // 1. Stroom. Zonder dit antwoordt geen register hieronder.
    let pm = Pmgr::open(t);
    if pm.is_none() {
        step(format_args!(
            "apcie: no PMGR table (ps-regs/ps-groups and devices)"
        ));
    }
    let gates = pm.as_ref().map_or(0, |p| p.power_on(node));
    step(format_args!("apcie: {gates} power gate(s) enabled"));
    let mut tuned = 0;
    let mut apply = |n: Node, prop: &str, base: u64| {
        let c = pmgr::tunables(&t, n, prop, base);
        tuned += c.unwrap_or(0);
        step(format_args!("apcie:   {prop} at {base:#x}: {c:?} line(s)"));
    };

    // 2. De gedeelde blokken.
    apply(node, "apcie-axi2af-tunables", axi);
    dev::write32(Pa(rc + 0x4), 0); // m1n1 zet dit zonder toelichting; wij ook.
    dev::mb();
    apply(node, "apcie-common-tunables", rc);
    apply(node, "apcie-phy-tunables", phy_blk);

    // 3. De PHY: twee klokken, dan uit reset.
    phy_clocks(phy)?;
    rmw(phy + PHY_CTRL, PHY_RESET_T8132, 0);
    dev::delay(now, MS);
    rmw(phy + 4, 0, 0x01);
    apply(node, "apcie-phy-ip-pll-tunables", phy_ip);
    apply(node, "apcie-phy-ip-auspma-tunables", phy_ip);
    rmw(phy + 4, 0, 0x10);

    // 4. De referentieklok en het root complex.
    rmw(phy_cmn, 0b11, 1);
    if !poll(phy + 0x8, 1, 1, 250 * MS) {
        return Err("apcie: PHY clock did not start");
    }
    rmw(phy + PHY_CTRL, 0, PHY_RUN);
    dev::write32(Pa(rc + 0x54), 0x140);
    dev::write32(Pa(rc + 0x50), 0x1);
    dev::mb();
    if !poll(rc + 0x58, 1, 1, 250 * MS) {
        return Err("apcie: root complex did not start");
    }

    // 5. De poorten. Het config-venster van poort N is dat van device N op
    // bus 0, RECHTSTREEKS uit het poortnummer (m1n1 schuift een teller mee
    // die op deze machine, zonder pci-bridge1, poort 2 in de config-space
    // van device 1 schreef; onschadelijk gebleken, niet bedoeld).
    let mut up = 0;
    for port in 0..ports {
        let Some(bridge) = t.child(node, bridge_name(port)) else {
            continue;
        };
        let i = port * per_port + SHARED_REGS;
        let (pb, pphy) = (reg(i), reg(i + 2));
        if pb == 0 || pphy == 0 {
            return Err("apcie: a port has no register windows");
        }
        let cfg = config + ((port as u64) << 15);
        step(format_args!(
            "apcie: port {port} base {pb:#x} phy {pphy:#x} config {cfg:#x}"
        ));
        init_port(&t, bridge, pb, pphy, cfg, &mut apply)?;
        up += 1;
    }
    println!(
        "apcie: brought up by HopOS, {gates} power gate(s), {tuned} tunable(s), {up} of {ports} port(s)"
    );
    Ok("apcie: brought up by HopOS")
}

/// De naam van de brug van poort `p` ("pci-bridge0" tot en met 7).
fn bridge_name(p: usize) -> &'static str {
    const NAMES: [&str; 8] = [
        "pci-bridge0",
        "pci-bridge1",
        "pci-bridge2",
        "pci-bridge3",
        "pci-bridge4",
        "pci-bridge5",
        "pci-bridge6",
        "pci-bridge7",
    ];
    NAMES.get(p).copied().unwrap_or("")
}

// De M6 (t8152), afgekeken van aurora-silicon (29-11): hun loader
// (`aura` src/j873.c `j873_pcie_prep`, J873g) en hun Linux
// (`drivers/pci/controller/pcie-apple.c`, `t8152_hw`, `apple_pcie_setup_link`).
const PHYPHY_CTL: u64 = 0x4;
const PHYPHY_STAT: u64 = 0x8;
/// PHYPHY + 4 bit 5: de AUS5-PHY staat dicht (zo laat iBoot hem achter).
const PHYPHY_GATED: u32 = 1 << 5;
const PHYPHY_UNGATE_REQ: u32 = 1 << 4;
const PHYPHY_RUN: u32 = 1 << 21;
const PHY_CMN_EN: u32 = 1 << 0;
/// De RC zoals iBoot hem achterlaat: + 0x50 bit 0 aan, + 4 de lane-cfg.
const RC_ENABLED: u64 = 0x50;
const RC_LANE_CFG: u64 = 0x4;
// De PHY van een poort (Linux `PHY_LANE_CFG`).
const LANE_REFCLK0REQ: u32 = 1 << 0;
const LANE_REFCLK1REQ: u32 = 1 << 1;
const LANE_REFCLK0ACK: u32 = 1 << 2;
const LANE_REFCLK1ACK: u32 = 1 << 3;
const LANE_REFBUF_OFF: u32 = 1 << 4;
const LANE_REFCLKEN: u32 = (1 << 9) | (1 << 10);
/// Linux `PORT_T8152_PIPE_RST` (in PORT_T602X_PERST) en de status ernaast.
const PORT_PIPE_RST: u32 = 1 << 16;
const PORT_PIPE_RST_STS: u64 = 0xa8;
/// De PHY van poort N: reg[2] + 0x10000 + 0x4000 * N (de tunables van de
/// ADT en de reg-vensters per poort).
const PORT_PHY_OFF: u64 = 0x1_0000;
const PORT_PHY_STRIDE: u64 = 0x4000;

/// De voorbereiding van de M6 (`j873_pcie_prep`): de PHY-tunables, de
/// AUS5-PHY uit zijn gate, PHY-common aan, de lane-cfg uit de ADT in de RC
/// (iBoot laat 0x103: alle lanes aan poort 0), en de DART-tunables van
/// apcie0 en apcie2 zolang die DART's nog niets doen. De poort zelf komt in
/// [`link_up_t8152`].
fn init_t8152(t: &Adt<'_>, chain: &fw::adt::Chain) -> Result<&'static str, Why> {
    let node = chain.node();
    let reg = |i: usize| t.reg_at(chain, i).map_or(0, |r| r.0);
    let (rc, phy, phyphy) = (reg(IDX_RC), reg(IDX_PHY), reg(3));
    if rc == 0 || phy == 0 || phyphy == 0 {
        return Err("apcie: incomplete reg set on /arm-io/apcie");
    }
    let lane_cfg = t
        .u32(node, "lane-cfg")
        .ok_or("apcie: no lane-cfg in the ADT")?;
    // De APCIE-domeinen: iBoot laat ze aan; aanzetten wat al aan staat kost
    // niets en vangt een iBoot die het niet deed.
    let named = Pmgr::open(*t).map_or(0, |p| p.power_on_named(T8152_POWER));
    let rd = |a: u64| dev::read32(Pa(a));
    step(format_args!(
        "apcie: t8152: rc {rc:#x} [50]={:#x} [4]={:#x} phyphy {phyphy:#x} [4]={:#x} lane-cfg {lane_cfg:#x}, {named} named domain(s) HOPOS_APCIE_T8152",
        rd(rc + RC_ENABLED),
        rd(rc + RC_LANE_CFG),
        rd(phyphy + PHYPHY_CTL)
    ));
    if rd(rc + RC_ENABLED) & 1 == 0 {
        return Err("apcie: the root complex is not enabled by iBoot, not touching it");
    }
    if rd(rc + RC_LANE_CFG) == lane_cfg && rd(phyphy + PHYPHY_CTL) & PHYPHY_GATED == 0 {
        return Ok("apcie: t8152: PHY already up");
    }
    let tuned = pmgr::tunables(t, node, "apcie-phy-tunables", phy).unwrap_or(0);
    if rd(phyphy + PHYPHY_CTL) & PHYPHY_GATED != 0 {
        rmw(phyphy + PHYPHY_CTL, 0, PHYPHY_UNGATE_REQ);
        if !poll(
            phyphy + PHYPHY_STAT,
            PHYPHY_UNGATE_REQ,
            PHYPHY_UNGATE_REQ,
            250 * MS,
        ) {
            return Err("apcie: t8152: the AUS5 PHY did not report ready");
        }
        rmw(phyphy + PHYPHY_CTL, PHYPHY_GATED, 0);
        rmw(phyphy, 0, PHYPHY_RUN);
    }
    rmw(phy + PHY_CMN_OFF, 0, PHY_CMN_EN);
    dev::write32(Pa(rc + RC_LANE_CFG), lane_cfg);
    dev::mb();
    let mut darts = 0;
    for d in ["/arm-io/dart-apcie0", "/arm-io/dart-apcie2"] {
        if let (Some(n), Some((base, _))) = (t.path(d), t.reg(d, 0)) {
            darts += pmgr::tunables(t, n, "dart-tunables-instance-0", base).unwrap_or(0);
        }
    }
    crate::serror_check("apcie t8152: the PHY bring-up");
    println!(
        "apcie: t8152: PHY up, {tuned} PHY tunable(s), lane-cfg {lane_cfg:#x}, {darts} DART tunable(s), phyphy [4]={:#x} HOPOS_APCIE_T8152",
        rd(phyphy + PHYPHY_CTL)
    );
    Ok("apcie: t8152: PHY up (the aurora-silicon recipe)")
}

/// De poort van de ethernet op de M6, zoals Linux' `apple_pcie_setup_link`
/// met `t8152_hw`: APPCLK, PERST# vast, de referentieklok op de PHY van de
/// poort (REFCLK0/1 met hun ack, REFBUF_OFF eraf, REFCLKEN), PERST# los,
/// de PIPE-reset van de lanes los, PORT_STATUS, en dan de training.
fn link_up_t8152(e: &Eth, timeout_ns: u64) -> Result<(), Why> {
    let b = e.port_base;
    if dev::read32(Pa(b + PORT_LINKSTS)) & 1 != 0 {
        return Ok(());
    }
    let t = fwinfo::adt().ok_or("no device tree")?;
    let phy = t
        .reg("/arm-io/apcie", IDX_PHY)
        .ok_or("apcie: no PHY block in the ADT")?
        .0
        + PORT_PHY_OFF
        + PORT_PHY_STRIDE * u64::from(e.port);
    let rd = |a: u64| dev::read32(Pa(a));
    rmw(b + PORT_APPCLK, 0, 1);
    gpio_set(e, e.perst_pin, false);
    rmw(phy, 0, LANE_REFCLK0REQ);
    if !poll(phy, LANE_REFCLK0ACK, LANE_REFCLK0ACK, 50 * MS) {
        println!(
            "apcie: t8152: port phy {phy:#x} lane cfg {:#x} HOPOS_APCIE_T8152",
            rd(phy)
        );
        return Err("apcie: t8152: REFCLK0 not acknowledged");
    }
    rmw(phy, 0, LANE_REFCLK1REQ);
    if !poll(phy, LANE_REFCLK1ACK, LANE_REFCLK1ACK, 50 * MS) {
        return Err("apcie: t8152: REFCLK1 not acknowledged");
    }
    rmw(phy, LANE_REFBUF_OFF, 0);
    dev::delay(now, 1_000);
    rmw(phy, 0, LANE_REFCLKEN);
    dev::delay(now, 200_000);
    rmw(b + PORT_RESET_T602X, 0, 1);
    gpio_set(e, e.perst_pin, true);
    if !poll(b + PORT_PIPE_RST_STS, 0xf, 0xf, 20 * MS) && rd(b + PORT_PIPE_RST_STS) & 0xf == 0 {
        println!(
            "apcie: t8152: lanes stuck in PIPE reset, sts {:#x} perst {:#x} HOPOS_APCIE_T8152",
            rd(b + PORT_PIPE_RST_STS),
            rd(b + PORT_RESET_T602X)
        );
        return Err("apcie: t8152: lanes stuck in PIPE reset");
    }
    rmw(b + PORT_RESET_T602X, PORT_PIPE_RST, 0);
    dev::delay(now, 100 * MS);
    if !poll(b + PORT_STATUS, 1, 1, 250 * MS) {
        return Err("apcie: t8152: port not ready");
    }
    dev::write32(Pa(b + PORT_LTSSMCTL), 1);
    dev::mb();
    if !poll(b + PORT_LINKSTS, 1, 1, timeout_ns) {
        println!(
            "apcie: t8152: no link, LINKSTS {:#x} HOPOS_APCIE_T8152",
            rd(b + PORT_LINKSTS)
        );
        return Err("apcie: t8152: link did not come up");
    }
    println!("apcie: t8152: link up on port {} HOPOS_APCIE_T8152", e.port);
    Ok(())
}

/// Vraagt de twee PHY-klokken aan en wacht op elke bevestiging.
fn phy_clocks(phy: u64) -> Result<(), Why> {
    rmw(phy + PHY_CTRL, 0, PHY_CLK0REQ);
    if !poll(phy + PHY_CTRL, PHY_CLK0ACK, PHY_CLK0ACK, 50 * MS) {
        return Err("apcie: PHY CLK0 not acknowledged");
    }
    rmw(phy + PHY_CTRL, 0, PHY_CLK1REQ);
    if !poll(phy + PHY_CTRL, PHY_CLK1ACK, PHY_CLK1ACK, 50 * MS) {
        return Err("apcie: PHY CLK1 not acknowledged");
    }
    Ok(())
}

/// De bring-up van één poort, in de volgorde van m1n1's T8122-tak.
fn init_port(
    t: &Adt<'_>,
    bridge: Node,
    pb: u64,
    pphy: u64,
    cfg: u64,
    apply: &mut impl FnMut(Node, &str, u64),
) -> Result<(), Why> {
    const FIRST: [(u64, u32); 13] = [
        (0x088, 0x110),
        (0x100, 0xffff_ffff),
        (0x148, 0xffff_ffff),
        (0x210, 0xffff_ffff),
        (0x080, 0),
        (0x084, 0),
        (0x104, 0xffff_fff0),
        (0x124, 0x100),
        (0x16c, 0),
        (0x13c, 0x10),
        (0x800, 0x10_0100),
        (0x808, 0x10_00ff),
        (0x82c, 0),
    ];
    const THEN: [(u64, u32); 6] = [
        (0x130, 0x300_0000),
        (0x140, 0x10),
        (0x144, 0x25_3770),
        (0x21c, 0),
        (0x834, 0),
        (0x83c, 0),
    ];
    for (off, v) in FIRST {
        dev::write32(Pa(pb + off), v);
    }
    for i in 0..16 {
        dev::write32(Pa(pb + PORT_RID2SID + 4 * i), 0);
    }
    for i in 0..512 {
        dev::write32(Pa(pb + PORT_MSIMAP + 4 * i), 0);
    }
    for (off, v) in THEN {
        dev::write32(Pa(pb + off), v);
    }
    dev::mb();
    apply(bridge, "apcie-config-tunables", pb);
    rmw(pb + PORT_APPCLK, 0, 1);

    rmw(pphy + PHY_CTRL, PHY_CLK0REQ | PHY_CLK1REQ, 0);
    phy_clocks(pphy)?;
    rmw(pphy + PHY_CTRL, 0x10, 0);
    rmw(pphy + PHY_CTRL, 0, 0x200);
    rmw(pphy + PHY_CTRL, 0, 0x400);

    rmw(pb + PORT_RESET_T602X, 0, 1);
    if !poll(pb + PORT_STATUS, 1, 1, 250 * MS) {
        return Err("apcie: port did not come up");
    }
    if !poll(pb + PORT_LINKSTS, 1 << 2, 0, 250 * MS) {
        return Err("apcie: port stayed busy");
    }

    // De DesignWare-kern: alleen-lezen-registers even open, de tunables van
    // de brug erin, snelheid en breedte vast, dicht.
    rmw(cfg + DBI_RO_WR, 0, 1);
    apply(bridge, "pcie-rc-tunables", cfg);
    apply(bridge, "pcie-rc-gen3-shadow-tunables", cfg);
    apply(bridge, "pcie-rc-gen4-shadow-tunables", cfg);
    let speed = max_link_speed(t, bridge);
    if speed > 0 {
        rmw(cfg + CAP + LNKCAP, LNKCAP_SLS, speed);
        rmw(cfg + CAP + LNKCAP2, LNKCAP2_SLS, ((1 << speed) - 1) << 1);
        let a = Pa(cfg + CAP + LNKCTL2);
        dev::write16(
            a,
            (dev::read16(a) & !LNKCTL2_TLS) | (speed as u16 & LNKCTL2_TLS),
        );
        rmw(cfg + LINK_WIDTH_CTL, 0, SPEED_CHANGE);
    }
    rmw(cfg + PORT_LINK_CTL, PORT_LINK_MODE, 1 << 16);
    rmw(cfg + LINK_WIDTH_CTL, LINK_WIDTH, 1 << 8);
    rmw(cfg + CAP + LNKCAP, LNKCAP_MLW, 1 << 4);
    rmw(cfg + DBI_RO_WR, 1, 0);
    Ok(())
}

/// De maximale linksnelheid van een brug. Staat er 1, dan mag het eerste
/// kind hem verhogen (`target-link-speed` of `expected-link-speed`, m1n1).
fn max_link_speed(t: &Adt<'_>, bridge: Node) -> u32 {
    let speed = t.u32(bridge, "maximum-link-speed").unwrap_or(0);
    if speed != 1 {
        return speed.min(4);
    }
    t.children(bridge)
        .next()
        .and_then(|c| {
            t.u32(c, "target-link-speed")
                .filter(|&v| v > 0)
                .or_else(|| t.u32(c, "expected-link-speed"))
        })
        .unwrap_or(speed)
        .min(4)
}

/// Zet een GPIO als uitgang op `v` (alleen DATA en MODE).
fn gpio_set(e: &Eth, pin: u64, v: bool) {
    let a = e.gpio + 4 * pin;
    rmw(a, 0xf, (1 << 1) | u32::from(v));
}

/// Brengt de link van de ethernet-poort op: referentieklok, PERST# over de
/// GPIO, de register-PERST, en de training. Tijden uit de ADT
/// (`t-refclk-to-perst`, `perst-to-config`: beide 100 ms).
pub fn link_up(timeout_ns: u64) -> Result<(), Why> {
    let e = ETH;
    if crate::chip::CHIP.soc == "t8152" {
        return link_up_t8152(e, timeout_ns);
    }
    let b = e.port_base;
    if dev::read32(Pa(b + PORT_LINKSTS)) & 1 != 0 {
        return Ok(());
    }
    rmw(b + PORT_APPCLK, 0, 1);
    gpio_set(e, e.perst_pin, false);
    dev::delay(now, 10 * MS);
    rmw(b + PORT_PERST, 0, 1);
    gpio_set(e, e.perst_pin, true);
    dev::delay(now, 100 * MS);
    if dev::read32(Pa(b + PORT_STATUS)) & 1 == 0 {
        return Err("apcie: ethernet port not ready");
    }
    dev::write32(Pa(b + PORT_LTSSMCTL), 1);
    dev::mb();
    if !poll(b + PORT_LINKSTS, 1, 1, timeout_ns) {
        return Err("apcie: link did not come up");
    }
    Ok(())
}

/// Het eerste AIC-nummer van het blok van de ethernet-poort: woord
/// [`eth_port`] van `/arm-io/apcie` "interrupts".
#[must_use]
pub fn port_irq_base() -> Option<u32> {
    let t = fwinfo::adt()?;
    let v = t.prop(t.path("/arm-io/apcie")?, "interrupts")?;
    let at = usize::from(ETH.port) * 4;
    let w = v.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(w.try_into().ok()?))
}

/// INTSTAT en INTMSK van de ethernet-poort, voor de regel van een lijn die
/// niet aankwam (INTMSK 0xfffffff0 laat INTA tot en met INTD door).
#[must_use]
pub fn port_intx() -> (u32, u32) {
    let b = ETH.port_base;
    (
        dev::read32(Pa(b + PORT_INTSTAT)),
        dev::read32(Pa(b + PORT_INTMSK)),
    )
}

/// Alle streams van de ethernet-DART op bypass: welke stream de poort aan
/// de RID van de NIC hangt, is niet gegarandeerd, en bypass op een
/// ongebruikte stream kost niets.
fn dart_bypass(e: &Eth) {
    for sid in 0..DART_STREAMS {
        dev::write32(Pa(e.dart + DART_TCR + 4 * sid), DART_BYPASS);
    }
    dev::mb();
}

// De t8110-DART (Linux `apple-dart.c`): per stream een TCR op 0x1000, en
// de streams aan met ENABLE_STREAMS (0xc00, schrijf-1-is-aan, een woord per
// 32 streams). iBoot laat ze op de M6 uit (aura `j873.c` toetst 0xc00 == 0).
const DART_ENABLE_STREAMS: u64 = 0xc00;

// De paginatabellen van de t8110-DART (Linux `io-pgtable-dart.c`, APPLE_DART2,
// en `apple-dart.c` t8110): 16 KiB pagina's, 2048 entries per tabel, drie
// niveaus voor een adres van meer dan 36 bits (TCR_FOUR_LEVEL).
const DART_PARAMS3: u64 = 0x08;
const DART_TTBR: u64 = 0x1400;
const DART_TTBR_VALID: u32 = 1 << 0;
const DART_TCR_TRANSLATE: u32 = 1 << 0;
const DART_TCR_FOUR_LEVEL: u32 = 1 << 3;
const DART_PTE_VALID: u64 = 1 << 0;
/// SUBPAGE_END (51:40) = 0xfff: de hele pagina.
const DART_PTE_SUBPAGE_ALL: u64 = 0xfff << 40;
/// PADDR_MASK = GENMASK(37, 10) na een schuif van 4.
const DART_PTE_ADDR: u64 = ((1 << 38) - 1) & !((1 << 10) - 1);
const DART_PAGE: u64 = 16 << 10;

/// Een PTE (tabel of blad) voor `pa` (16 KiB-gealigneerd).
const fn dart_pte(pa: u64, leaf: bool) -> u64 {
    let base = ((pa >> 4) & DART_PTE_ADDR) | DART_PTE_VALID;
    if leaf {
        base | DART_PTE_SUBPAGE_ALL
    } else {
        base
    }
}

/// SID `sid` van de DART vertaalt, met een identity-map van de DMA-regio
/// van de NIC (IOVA == PA, zodat de driver blijft zoals hij is). De drie
/// tabellen (L1, L2, L3) liggen in de laatste 64 KiB van die regio, die
/// Normal-NC is: de DART ziet ze zonder cache-onderhoud. De regio moet in
/// één L3-tabel passen (32 MiB, gealigneerd).
fn dart_identity(e: &Eth, sid: u32) -> Result<(), Why> {
    let (base, size) = (crate::NET_DMA.base.0, crate::NET_DMA.size);
    let span = 2048 * DART_PAGE;
    if base % span + size > span || size < 0x10_0000 {
        return Err("apcie: the NIC's DMA region does not fit one DART L3 table");
    }
    let tables = base + size - 0x1_0000;
    let (l1, l2, l3) = (tables, tables + DART_PAGE, tables + 2 * DART_PAGE);
    for a in (tables..tables + 3 * DART_PAGE).step_by(8) {
        dev::write64(Pa(a), 0);
    }
    let idx = |shift: u32| (base >> shift) & 0x7ff;
    dev::write64(Pa(l1 + 8 * idx(36)), dart_pte(l2, false));
    dev::write64(Pa(l2 + 8 * idx(25)), dart_pte(l3, false));
    // De tabellen zelf niet: wat de NIC adresseert, is de rest van de regio.
    let pages = (tables - base) / DART_PAGE;
    for p in 0..pages {
        let pa = base + p * DART_PAGE;
        dev::write64(Pa(l3 + 8 * idx(14).wrapping_add(p)), dart_pte(pa, true));
    }
    dev::mb();
    let g = cpu::vectors::guarded_read32;
    let params3 = g(e.dart + DART_PARAMS3).unwrap_or(0);
    let va_bits = (params3 >> 16) & 0x3f;
    let tcr_a = e.dart + DART_TCR + 4 * u64::from(sid);
    let ttbr_a = e.dart + DART_TTBR + 4 * u64::from(sid);
    let en = e.dart + DART_ENABLE_STREAMS + 4 * u64::from(sid / 32);
    let ttbr = DART_TTBR_VALID | (((l1 >> 14) as u32) << 2);
    dev::write32(Pa(ttbr_a), ttbr);
    dev::write32(Pa(tcr_a), DART_TCR_TRANSLATE | DART_TCR_FOUR_LEVEL);
    dev::write32(Pa(en), g(en).unwrap_or(0) | (1 << (sid % 32)));
    dev::mb();
    println!(
        "apcie: dart {:#x} sid {sid}: identity map {base:#x}+{:#x} ({pages} pages), tables at {l1:#x}, va {va_bits} bits, ttbr {:?} tcr {:?} streams {:?} HOPOS_APCIE_DART",
        e.dart,
        tables - base,
        g(ttbr_a),
        g(tcr_a),
        g(en)
    );
    if va_bits != 0 && (base + size) >> va_bits != 0 {
        return Err("apcie: the DART's VA is too narrow for an identity map at 1 TiB");
    }
    Ok(())
}

/// Koppelt RID `bdf` aan DART-stream 0 op plek `idx`.
fn map_rid(e: &Eth, idx: u64, bdf: Bdf) {
    // Linux `apple_pcie_enable_device`: VALID | (sid << 16) | rid.
    let sid = e.iommu_sid.unwrap_or(0) & 0x7fff;
    let v = RID2SID_VALID
        | (sid << 16)
        | (u32::from(bdf.bus) << 8)
        | (u32::from(bdf.dev) << 3)
        | u32::from(bdf.func);
    dev::write32(Pa(e.port_base + PORT_RID2SID + 4 * idx), v);
    dev::mb();
}

/// De config-space van de APCIe (bussen 0 tot en met de bus achter de
/// ethernet-poort).
fn ecam(e: &Eth) -> Ecam {
    // SAFETY: de ECAM van `/arm-io/apcie` (reg[0], 256 MB), onder 512 GB en
    // dus Device-gemapt (`mmu::build`); na [`init`] antwoordt hij.
    unsafe { Ecam::new(Pa(e.ecam), 0, e.port) }
}

/// Wat de enumeratie opleverde: het endpoint, zijn BAR's en zijn
/// config-space.
pub struct Endpoint {
    /// De functie.
    pub f: Function,
    /// BAR0 (CPU-adres; de tg3).
    pub bar0: u64,
    /// BAR2 (CPU-adres, 0 = geen; de Realtek: BAR0 is daar de I/O-alias).
    pub bar2: u64,
    /// De ECAM-config-space van de functie (4 KB).
    pub cfg: u64,
}

/// Link op, DART in bypass, brug geconfigureerd, BAR's toegewezen: het
/// endpoint achter de ethernet-poort.
pub fn enumerate_nic() -> Result<Endpoint, Why> {
    link_up(500 * MS)?;
    let t = ETH;
    let (mmio, mmio_size, bus_n) = (t.mmio, t.mmio_size, t.port);
    match t.iommu_sid {
        Some(sid) => dart_identity(t, sid)?,
        None => dart_bypass(t),
    }
    let e = ecam(t);
    let br = Bdf::new(0, t.port, 0).ok_or("bad bridge address")?;
    // Busnummers: primary 0, secondary en subordinate ETH_BUS.
    let bus = e.read32(br, 0x18);
    e.write32(
        br,
        0x18,
        (bus & !0x00ff_ffff) | (u32::from(bus_n) << 8) | (u32::from(bus_n) << 16),
    );
    // Het prefetch-venster (64-bit) en het niet-prefetchbare venster uit.
    let end = mmio + mmio_size - 1;
    e.write32(
        br,
        0x24,
        ((((end >> 20) & 0xfff) as u32) << 20)
            | (1 << 16)
            | ((((mmio >> 20) & 0xfff) as u32) << 4)
            | 1,
    );
    e.write32(br, 0x28, (mmio >> 32) as u32);
    e.write32(br, 0x2c, (end >> 32) as u32);
    e.write32(br, 0x20, 0x0000_fff0);
    dev::mb();
    dev::delay(now, 10 * MS);
    let f = driver_pcie::find(&e, bus_n, |f| !f.is_bridge()).ok_or("link up but no endpoint")?;
    let mut win = MmioWindow::new(mmio, mmio_size);
    let bars = f
        .assign_bars(&e, &mut win)
        .map_err(|_| "BAR assignment failed")?;
    // Alleen memory-BAR's (`assign_bars` laat I/O leeg): de tg3 heeft BAR0,
    // de Realtek BAR2 (zijn BAR0 is de I/O-alias).
    let mem = |i: usize| {
        bars.get(i)
            .and_then(driver_pcie::Bar::mem)
            .map_or(0, |b| b.0)
    };
    let (bar0, bar2) = (mem(0), mem(2));
    if bar0 == 0 && bar2 == 0 {
        return Err("no memory BAR on the endpoint");
    }
    map_rid(t, 0, f.bdf);
    f.enable(&e);
    // De brug: memory-decode en bus-master.
    e.write32(br, 0x04, e.read32(br, 0x04) | 0x6);
    dev::mb();
    let cfg = t.ecam + f.bdf.ecam_offset();
    Ok(Endpoint { f, bar0, bar2, cfg })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dart_ptes_like_linux() {
        // io-pgtable-dart APPLE_DART2: (pa >> 4) & GENMASK(37, 10), VALID,
        // en voor een blad SUBPAGE_END = 0xfff.
        let pa = 0x101_1000_4000u64;
        assert_eq!(dart_pte(pa, false), ((pa >> 4) & DART_PTE_ADDR) | 1);
        assert_eq!(dart_pte(pa, true) >> 40, 0xfff);
        assert_eq!(dart_pte(pa, true) & 1, 1);
        assert_eq!(DART_PTE_ADDR, 0x3f_ffff_fc00);
        // De NIC-regio van de M6 (0x101_1000_0000) zit in L1 16, L2 0x88.
        assert_eq!((0x101_1000_0000u64 >> 36) & 0x7ff, 0x10);
        assert_eq!((0x101_1000_0000u64 >> 25) & 0x7ff, 0x88);
    }

    #[test]
    fn bridge_names_and_masks() {
        assert_eq!(bridge_name(2), "pci-bridge2");
        assert_eq!(bridge_name(9), "");
        // De GENMASK(6,1)-les van 29-08.
        assert_eq!(LNKCAP2_SLS & (1 << 7), 0);
        assert_eq!(((1u32 << 3) - 1) << 1, 0b1110);
    }
}
