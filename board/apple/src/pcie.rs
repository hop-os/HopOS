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
///
/// `None` op een chip die nog niet gemeten is: dan meldt [`survey`] wat de
/// ADT zegt, en komt er geen NIC.
static ETH: Option<Eth> = crate::chip::CHIP.eth;

/// De tabel, of waarom er geen is.
fn eth() -> Result<&'static Eth, Why> {
    ETH.as_ref()
        .ok_or("apcie: no ethernet table for this chip yet (board/apple/src/chip.rs)")
}

/// Het poortnummer van de ethernet-poort (0 zonder tabel).
#[must_use]
pub fn eth_port() -> u8 {
    ETH.as_ref().map_or(0, |e| e.port)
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

// De apcie-node: config, RC en het PHY-blok staan op elke chip van de
// T8122-tak op dezelfde plek; de rest per recept ([`Recipe`]).
const IDX_CONFIG: usize = 0;
const IDX_RC: usize = 1;
const IDX_PHY: usize = 2;
const PHY_CMN_OFF: u64 = 0x4000;
/// PHYCMN_CLK: bit 31 = de referentieklok van 100 MHz staat (m1n1
/// `APCIE_PHYCMN_CLK_100MHZ`; alleen de M5-tak wacht erop).
const PHYCMN_CLK_100MHZ: u32 = 1 << 31;

/// Wat per chip verschilt in m1n1's T8122-tak (`struct reg_info` en de
/// takken op `type`), letterlijk overgenomen: de M4 uit `regs_t8132`
/// (BEWEZEN 29-08), de M5 uit PR #747 (`regs_t8142`, nog niet gemerged op
/// 27-11, niet op ons ijzer geweest). Voor de M6 heeft m1n1 nog niets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipe {
    /// De naam, zoals `hopos.apcie` hem noemt.
    pub name: &'static str,
    /// Gedeelde reg-vensters vóór die van de poorten.
    shared_regs: usize,
    /// De reg-index van PHY-IP en van AXI2AF.
    idx_phy_ip: usize,
    idx_axi: usize,
    /// De PHY op het PHY-blok (m1n1: `phy_base[0] += 0x8000`, op de M5
    /// 0x20000, "the PHY-PHY block is reg[3] = reg[2] + 0x20000").
    phy_off: u64,
    /// Wachten op de referentieklok vóór de PHY-klokken (M5, T602X).
    refclk_wait: bool,
    /// `AppleT8142PCIe::_initializeGen4Phy`: bit 16 van PHY-IP + 0x90 wissen.
    gen4_clear: bool,
    /// Wat de PHY_CTRL na de klok krijgt (0x200 op de T8122-tak, bit 27 op
    /// de M5: `APCIECoreRCGen4::_apcieGPInit`).
    phy_run: u32,
    /// PMGR-domeinen op naam, ouders eerst, naast `clock-gates` (de M6: die
    /// lijst is leeg, de domeinen heten `APCIE_*`).
    power: &'static [&'static str],
    /// Meten en kandidaten proberen bij de PHY-klokken ([`probe_phy`]): een
    /// recept dat nog op geen ijzer bewezen is.
    probe: bool,
    /// De M6-weg ([`init_t8152`], [`link_up_t8152`]): iBoot laat de RC aan
    /// en alleen de AUS5-PHY dicht; de poort gaat zoals Linux' pcie-apple
    /// van aurora-silicon hem opzet.
    aura: bool,
}

/// De M4 (`apcie,t8132`).
pub const T8132: Recipe = Recipe {
    name: "t8132",
    shared_regs: 7,
    idx_phy_ip: 3,
    idx_axi: 4,
    phy_off: 0x8000,
    refclk_wait: false,
    gen4_clear: false,
    phy_run: 0x200,
    power: &[],
    probe: false,
    aura: false,
};

/// De M5 (`apcie,t8142`, m1n1 PR #747).
pub const T8142: Recipe = Recipe {
    name: "t8142",
    shared_regs: 8,
    idx_phy_ip: 4,
    idx_axi: 5,
    phy_off: 0x2_0000,
    refclk_wait: true,
    gen4_clear: true,
    phy_run: 1 << 27,
    power: &[],
    probe: false,
    aura: false,
};

/// De M6 (`apcie,t8152`): m1n1 heeft er nog geen (27-11). De ADT van 29-11
/// legt hem naast de M5: dezelfde gedeelde vensters (RC, PHY, PHY-PHY op
/// reg[2] + 0x20000, PHY-IP, AXI2AF) plus twee, dus 10 gedeeld en 6 per
/// poort. De stappen zijn die van de M5; ONGETOETST op ijzer.
///
/// Stroom: `clock-gates` en `power-gates` van de apcie zijn leeg (ADT
/// 29-11), de domeinen staan in de PMGR als boom met twee bladeren:
/// APCIE_GP_AUS5 en APCIE_ST0_AUS5, met daarboven APCIE_AON_*, APCIE_PHY_SW,
/// APCIE_SYS_GP/ST0 en APCIE_GP/ST0 (de OCLA's zijn debug en blijven uit).
/// De bladeren aan, ouders eerst, zet de hele keten aan.
pub const T8152: Recipe = Recipe {
    name: "t8152",
    shared_regs: 10,
    power: &["APCIE_GP_AUS5", "APCIE_ST0_AUS5"],
    probe: true,
    aura: true,
    ..T8142
};

/// Het recept bij de compatible van `/arm-io/apcie`, of wat `hopos.apcie`
/// afdwingt (`t8132`, `t8142`, `t8152`): op een chip zonder recept is
/// proberen een keuze van de mens, niet van de kern.
#[must_use]
pub fn recipe(compatible: impl Fn(&str) -> bool, force: &str) -> Option<Recipe> {
    match force {
        "t8132" => return Some(T8132),
        "t8142" => return Some(T8142),
        "t8152" => return Some(T8152),
        _ => {}
    }
    if compatible("apcie,t8132") {
        Some(T8132)
    } else if compatible("apcie,t8142") {
        Some(T8142)
    } else if compatible("apcie,t8152") {
        Some(T8152)
    } else {
        None
    }
}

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
    if let Some(e) = &crate::chip::CHIP.eth {
        assert!(e.mmio.is_multiple_of(1 << 20) && e.mmio_size.is_power_of_two());
    }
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
/// een werkende link neerhalen. Geeft de bootregel. `force` is
/// `hopos.apcie` ([`recipe`]).
pub fn init(force: &str) -> Result<&'static str, Why> {
    let e = eth()?;
    let root = dev::read32(Pa(e.ecam));
    if root != u32::MAX && root != 0 {
        return Ok("apcie: already up, left as the boot loader set it");
    }
    let t = fwinfo::adt().ok_or("no device tree")?;
    let chain = t.trace("/arm-io/apcie").ok_or("no /arm-io/apcie")?;
    let node = chain.node();
    let r = recipe(|c| fwinfo::compatible(&t, node, c), force).ok_or(
        "apcie: no recipe for this controller's compatible (m1n1 has none either); hopos.apcie=t8132|t8142 forces one",
    )?;
    if r.aura {
        return init_t8152(&t, &chain, r);
    }
    let reg = |i: usize| t.reg_at(&chain, i).map_or(0, |r| r.0);
    let (config, rc, phy_ip, axi) = (
        reg(IDX_CONFIG),
        reg(IDX_RC),
        reg(r.idx_phy_ip),
        reg(r.idx_axi),
    );
    let phy_blk = reg(IDX_PHY);
    if config == 0 || rc == 0 || phy_blk == 0 || phy_ip == 0 || axi == 0 {
        return Err("incomplete reg set on /arm-io/apcie");
    }
    let (phy, phy_cmn) = (phy_blk + r.phy_off, phy_blk + PHY_CMN_OFF);
    let ports = t.u32(node, "#ports").unwrap_or(0) as usize;
    let nregs = t.prop(node, "reg").map_or(0, |r| r.len() / 16);
    if ports == 0 || nregs <= r.shared_regs || !(nregs - r.shared_regs).is_multiple_of(ports) {
        return Err("apcie: ports and reg windows do not divide");
    }
    let per_port = (nregs - r.shared_regs) / ports;
    step(format_args!(
        "apcie: recipe {} config {config:#x} rc {rc:#x} phy {phy:#x} phy-ip {phy_ip:#x} axi {axi:#x}, {ports} ports, {per_port} reg/port",
        r.name
    ));

    // 1. Stroom. Zonder dit antwoordt geen register hieronder.
    let pm = Pmgr::open(t);
    if pm.is_none() {
        step(format_args!(
            "apcie: no PMGR table (ps-regs/ps-groups and devices)"
        ));
    }
    let gates = pm.as_ref().map_or(0, |p| p.power_on(node));
    let named = pm.as_ref().map_or(0, |p| p.power_on_named(r.power));
    step(format_args!(
        "apcie: {gates} power gate(s) enabled, {named} of {} named domain(s) {:?}",
        r.power.len(),
        r.power
    ));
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
    if r.refclk_wait && !poll(phy_cmn, PHYCMN_CLK_100MHZ, PHYCMN_CLK_100MHZ, 250 * MS) {
        return Err("apcie: reference clock not available");
    }

    // 3. De PHY: twee klokken, dan uit reset. Op een chip zonder bewezen
    // recept (de M6) eerst een meting en dan de kandidaten na elkaar.
    let phy = if r.probe {
        survey_windows(&t, &chain, nregs);
        probe_phy(phy_blk, phy, phy_cmn, rc)?
    } else {
        phy_clocks(phy)?;
        phy
    };
    rmw(phy + PHY_CTRL, PHY_RESET_T8132, 0);
    dev::delay(now, MS);
    rmw(phy + 4, 0, 0x01);
    apply(node, "apcie-phy-ip-pll-tunables", phy_ip);
    apply(node, "apcie-phy-ip-auspma-tunables", phy_ip);
    if r.gen4_clear {
        rmw(phy_ip + 0x90, 1 << 16, 0);
    }
    rmw(phy + 4, 0, 0x10);

    // 4. De referentieklok en het root complex.
    rmw(phy_cmn, 0b11, 1);
    if !poll(phy + 0x8, 1, 1, 250 * MS) {
        return Err("apcie: PHY clock did not start");
    }
    rmw(phy + PHY_CTRL, 0, r.phy_run);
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
        let i = port * per_port + r.shared_regs;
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
fn init_t8152(t: &Adt<'_>, chain: &fw::adt::Chain, r: Recipe) -> Result<&'static str, Why> {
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
    let named = Pmgr::open(*t).map_or(0, |p| p.power_on_named(r.power));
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

/// Een kaart van elk reg-venster van de apcie, alleen gewaakte reads
/// (`HOPOS_APCIE_MAP`): per venster de woorden die leesbaar en niet nul
/// zijn, met een stap die bij de maat past (een klein venster per woord,
/// een groot per 4 KiB). Ronde 7 van de M6 (29-11): +0x20000 leeft maar
/// neemt CLK0REQ niet aan; waar zit de klokaanvraag dan?
fn survey_windows(t: &Adt<'_>, chain: &fw::adt::Chain, nregs: usize) {
    let g = cpu::vectors::guarded_read32;
    for i in 1..nregs.min(12) {
        let Some((base, size)) = t.reg_at(chain, i) else {
            continue;
        };
        let step: u64 = if size <= 0x4000 { 4 } else { 0x1000 };
        let mut line = [(0u64, 0u32); 6];
        let (mut n, mut aborts, mut zeros) = (0usize, 0u32, 0u32);
        let mut off = 0;
        while off < size.min(0x80_0000) {
            match g(base + off) {
                None => aborts += 1,
                Some(0) => zeros += 1,
                Some(v) => {
                    if let Some(slot) = line.get_mut(n) {
                        *slot = (off, v);
                    }
                    n += 1;
                    if n == line.len() {
                        println!(
                            "apcie: map: reg[{i}] {base:#x} +{:#x}={:#x} +{:#x}={:#x} +{:#x}={:#x} +{:#x}={:#x} +{:#x}={:#x} +{:#x}={:#x} HOPOS_APCIE_MAP",
                            line[0].0,
                            line[0].1,
                            line[1].0,
                            line[1].1,
                            line[2].0,
                            line[2].1,
                            line[3].0,
                            line[3].1,
                            line[4].0,
                            line[4].1,
                            line[5].0,
                            line[5].1
                        );
                        n = 0;
                    }
                }
            }
            off += step;
        }
        for (o, v) in line.iter().take(n) {
            println!("apcie: map: reg[{i}] {base:#x} +{o:#x}={v:#x} HOPOS_APCIE_MAP");
        }
        println!(
            "apcie: map: reg[{i}] {base:#x}+{size:#x} step {step:#x}: {aborts} abort(s), {zeros} zero(s) HOPOS_APCIE_MAP"
        );
    }
    crate::serror_check("apcie map");
}

/// De PHY-klokken op een chip zonder bewezen recept (de M6, 29-11). Ronde 5:
/// CLK0 kwam op reg[2] + 0x20000 niet binnen 50 ms, met de APCIE-domeinen
/// aan en de referentieklok op 100 MHz. Ronde 6: een gewone lees van
/// reg[2] + 0 gaf een synchrone abort (dat woord bestaat niet; de
/// tunables raken alleen +0x10000/+0x14000/+0x18000, de PHY per poort, en
/// +0x20000). Daarom nu alleen `cpu::vectors::guarded_read32`: eerst een
/// kaart van wat leesbaar is, dan de aanvraag op `phy` met 500 ms, elk met
/// een regel (`HOPOS_APCIE_PROBE`). Geeft `phy` als beide klokken
/// bevestigden.
fn probe_phy(blk: u64, phy: u64, cmn: u64, rc: u64) -> Result<u64, Why> {
    let g = cpu::vectors::guarded_read32;
    let show = |v: Option<u32>| v.map_or(u64::MAX, u64::from);
    for (name, base) in [
        ("blk", blk),
        ("cmn", cmn),
        ("blk+8000", blk + 0x8000),
        ("phy0", blk + 0x1_0000),
        ("phy1", blk + 0x1_4000),
        ("phy2", blk + 0x1_8000),
        ("phy", phy),
        ("phy+4000", phy + 0x4000),
        ("rc", rc),
        ("rc+50", rc + 0x50),
    ] {
        println!(
            "apcie: probe: {name} {base:#x}: {:#x} {:#x} {:#x} {:#x} (ffffffffffffffff = abort) HOPOS_APCIE_PROBE",
            show(g(base)),
            show(g(base + 4)),
            show(g(base + 8)),
            show(g(base + 0xc))
        );
    }
    crate::serror_check("apcie probe: the read map");
    let before = g(phy + PHY_CTRL).ok_or("apcie: the PHY control word aborts")?;
    rmw(phy + PHY_CTRL, 0, PHY_CLK0REQ);
    let ack0 = poll(phy + PHY_CTRL, PHY_CLK0ACK, PHY_CLK0ACK, 500 * MS);
    let mid = show(g(phy + PHY_CTRL));
    let ack1 = ack0 && {
        rmw(phy + PHY_CTRL, 0, PHY_CLK1REQ);
        poll(phy + PHY_CTRL, PHY_CLK1ACK, PHY_CLK1ACK, 500 * MS)
    };
    let serr = crate::serror_check("apcie probe: the PHY clock request");
    println!(
        "apcie: probe: phy {phy:#x} CTRL {before:#x} -> {mid:#x} -> {:#x}, clk0 {ack0} clk1 {ack1}, serror {serr} HOPOS_APCIE_PROBE",
        show(g(phy + PHY_CTRL))
    );
    if ack0 && ack1 {
        Ok(phy)
    } else {
        rmw(phy + PHY_CTRL, PHY_CLK0REQ | PHY_CLK1REQ, 0);
        Err("apcie: the PHY did not acknowledge its clocks (see the probe lines)")
    }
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
    let touch = |what: &str| {
        dev::mb();
        println!(
            "apcie:   {what:<22} LINKSTS {:#x}",
            dev::read32(Pa(pb + PORT_LINKSTS))
        );
    };
    touch("port ready");

    // De DesignWare-kern: alleen-lezen-registers even open, de tunables van
    // de brug erin, snelheid en breedte vast, dicht.
    rmw(cfg + DBI_RO_WR, 0, 1);
    touch("DBI open");
    apply(bridge, "pcie-rc-tunables", cfg);
    apply(bridge, "pcie-rc-gen3-shadow-tunables", cfg);
    apply(bridge, "pcie-rc-gen4-shadow-tunables", cfg);
    touch("rc tunables");
    let speed = max_link_speed(t, bridge);
    if speed > 0 {
        rmw(cfg + CAP + LNKCAP, LNKCAP_SLS, speed);
        rmw(cfg + CAP + LNKCAP2, LNKCAP2_SLS, ((1 << speed) - 1) << 1);
        let a = Pa(cfg + CAP + LNKCTL2);
        dev::write16(
            a,
            (dev::read16(a) & !LNKCTL2_TLS) | (speed as u16 & LNKCTL2_TLS),
        );
        touch("speed");
        rmw(cfg + LINK_WIDTH_CTL, 0, SPEED_CHANGE);
        touch("speed change");
    }
    rmw(cfg + PORT_LINK_CTL, PORT_LINK_MODE, 1 << 16);
    touch("lane mode");
    rmw(cfg + LINK_WIDTH_CTL, LINK_WIDTH, 1 << 8);
    touch("link width");
    rmw(cfg + CAP + LNKCAP, LNKCAP_MLW, 1 << 4);
    touch("LNKCAP width");
    rmw(cfg + DBI_RO_WR, 1, 0);
    touch("DBI closed");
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
    let e = eth()?;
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
    let at = usize::from(ETH.as_ref()?.port) * 4;
    let w = v.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(w.try_into().ok()?))
}

/// INTSTAT en INTMSK van de ethernet-poort, voor de regel van een lijn die
/// niet aankwam (INTMSK 0xfffffff0 laat INTA tot en met INTD door).
#[must_use]
pub fn port_intx() -> (u32, u32) {
    let Some(e) = ETH.as_ref() else { return (0, 0) };
    let b = e.port_base;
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

/// Eén stream van de DART aan, in bypass (DART en DAPF), voor een SID die
/// de ADT als bypass noemt (`bypass-16` op `dart-apcie2` van de M6, `sid` =
/// 16 17 18). Met de stand ervoor en erna (`HOPOS_APCIE_DART`).
fn dart_stream_bypass(e: &Eth, sid: u32) {
    let tcr = e.dart + DART_TCR + 4 * u64::from(sid);
    let en = e.dart + DART_ENABLE_STREAMS + 4 * u64::from(sid / 32);
    let g = cpu::vectors::guarded_read32;
    let before = (g(tcr), g(en));
    dev::write32(Pa(tcr), DART_BYPASS);
    dev::write32(Pa(en), 1 << (sid % 32));
    dev::mb();
    println!(
        "apcie: dart {:#x} sid {sid}: tcr {:?} -> {:?}, streams {:?} -> {:?} HOPOS_APCIE_DART",
        e.dart,
        before.0,
        g(tcr),
        before.1,
        g(en)
    );
    dart_report();
}

/// De foutregisters van de DART van de ethernet (0x100..0x180, gewaakt):
/// loopt de NIC met zijn DMA tegen de DART aan? Alleen woorden die niet nul
/// zijn (`HOPOS_APCIE_DART`).
pub fn dart_report() {
    let Some(e) = ETH.as_ref() else { return };
    let g = cpu::vectors::guarded_read32;
    let mut line = [(0u64, 0u32); 8];
    let mut n = 0;
    for off in (0x100..0x180).step_by(4) {
        if let Some(v) = g(e.dart + off).filter(|&v| v != 0)
            && let Some(slot) = line.get_mut(n)
        {
            *slot = (off, v);
            n += 1;
        }
    }
    let mut text = [0u8; 200];
    let mut w = 0;
    for (off, v) in line.iter().take(n) {
        let s = format_hex(*off, *v);
        for b in s.iter().take_while(|&&b| b != 0) {
            if let Some(slot) = text.get_mut(w) {
                *slot = *b;
                w += 1;
            }
        }
    }
    if w == 0 {
        return;
    }
    println!(
        "apcie: dart {:#x} errors: {} HOPOS_APCIE_DART",
        e.dart,
        core::str::from_utf8(text.get(..w).unwrap_or_default()).unwrap_or("?")
    );
}

/// `+off=value ` als bytes, voor [`dart_report`] (geen heap).
fn format_hex(off: u64, v: u32) -> [u8; 24] {
    let mut out = [0u8; 24];
    let hex = |n: u64| b"0123456789abcdef"[(n & 0xf) as usize];
    let mut i = 0;
    let mut put = |b: u8| {
        if let Some(s) = out.get_mut(i) {
            *s = b;
            i += 1;
        }
    };
    put(b'+');
    for sh in (0..12).step_by(4).rev() {
        put(hex(off >> sh));
    }
    put(b'=');
    for sh in (0..32).step_by(4).rev() {
        put(hex(u64::from(v) >> sh));
    }
    put(b' ');
    out
}

/// Koppelt RID `bdf` aan DART-stream 0 op plek `idx`.
fn map_rid(e: &Eth, idx: u64, bdf: Bdf) {
    // Linux `apple_pcie_enable_device`: VALID | (sid << 16) | rid.
    let sid = e.iommu_sid.or(e.bypass_sid).unwrap_or(0) & 0x7fff;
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
    let t = eth()?;
    let (mmio, mmio_size, bus_n) = (t.mmio, t.mmio_size, t.port);
    match (t.iommu_sid, t.bypass_sid) {
        (Some(sid), _) => dart_identity(t, sid)?,
        (None, None) => dart_bypass(t),
        (None, Some(sid)) => dart_stream_bypass(t, sid),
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
    if t.iommu_sid.is_some() {
        dart_report();
    }
    f.enable(&e);
    // De brug: memory-decode en bus-master.
    e.write32(br, 0x04, e.read32(br, 0x04) | 0x6);
    dev::mb();
    let cfg = t.ecam + f.bdf.ecam_offset();
    Ok(Endpoint { f, bar0, bar2, cfg })
}

/// Een property als 32-bit-woorden (LE), hoogstens 48: genoeg voor
/// `function-perst`, `interrupts` en `ranges`, zonder een regel van een
/// kilometer.
struct Words<'a>(&'a [u8]);

impl core::fmt::Display for Words<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, w) in self.0.chunks(4).take(48).enumerate() {
            let mut b = [0u8; 4];
            for (d, s) in b.iter_mut().zip(w) {
                *d = *s;
            }
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{:x}", u32::from_le_bytes(b))?;
        }
        if self.0.len() > 48 * 4 {
            write!(f, " ... ({} bytes)", self.0.len())?;
        }
        Ok(())
    }
}

/// De teksten van een compatible, met `|` ertussen.
struct Compat<'a>(Option<&'a [u8]>);

impl core::fmt::Display for Compat<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Some(v) = self.0 else {
            return f.write_str("-");
        };
        let mut first = true;
        for part in v.split(|&c| c == 0).filter(|p| !p.is_empty()) {
            if !first {
                f.write_str("|")?;
            }
            first = false;
            f.write_str(core::str::from_utf8(part).unwrap_or("?"))?;
        }
        Ok(())
    }
}

/// Wat de ADT over de PCIe van een chip zonder [`ETH`]-tabel zegt: elk
/// getal dat `chip::Eth` en het [`Recipe`] nodig hebben, één keer in de
/// bootlog (`HOPOS_APCIE_SURVEY`). Alleen lezen uit de boom; geen register
/// van de controller wordt aangeraakt. Op de M6 (28-11) is dit de eerste
/// boot: daarna gaan de getallen in `chip.rs`.
pub fn survey() {
    let Some(t) = fwinfo::adt() else {
        println!("apcie: survey: no ADT HOPOS_APCIE_SURVEY");
        return;
    };
    let Some(chain) = t.trace("/arm-io/apcie") else {
        println!("apcie: survey: no /arm-io/apcie HOPOS_APCIE_SURVEY");
        return;
    };
    let n = chain.node();
    let nregs = t.prop(n, "reg").map_or(0, |r| r.len() / 16);
    println!(
        "apcie: survey: compatible {} #ports {} {} reg windows HOPOS_APCIE_SURVEY",
        Compat(t.prop(n, "compatible")),
        t.u32(n, "#ports").unwrap_or(0),
        nregs
    );
    for i in 0..nregs {
        if let Some((a, l)) = t.reg_at(&chain, i) {
            println!("apcie: survey:   reg[{i}] {a:#x}+{l:#x}");
        }
    }
    for p in ["interrupts", "ranges", "#address-cells", "#size-cells"] {
        if let Some(v) = t.prop(n, p) {
            println!("apcie: survey:   {p}: {}", Words(v));
        }
    }
    for port in 0..8 {
        let Some(b) = t.child(n, bridge_name(port)) else {
            continue;
        };
        println!(
            "apcie: survey: {} max-speed {} function-perst [{}]",
            bridge_name(port),
            t.u32(b, "maximum-link-speed").unwrap_or(0),
            Words(t.prop(b, "function-perst").unwrap_or(&[]))
        );
        for c in t.children(b) {
            println!(
                "apcie: survey:   child {} compatible {} mac [{}]",
                t.name(c).unwrap_or("?"),
                Compat(t.prop(c, "compatible")),
                Words(t.prop(c, "local-mac-address").unwrap_or(&[]))
            );
        }
    }
    const DARTS: [&str; 4] = [
        "/arm-io/dart-apcie0",
        "/arm-io/dart-apcie1",
        "/arm-io/dart-apcie2",
        "/arm-io/dart-apcie3",
    ];
    for d in DARTS.into_iter().chain(["/arm-io/gpio0"]) {
        if let (Some(node), Some((a, l))) = (t.path(d), t.reg(d, 0)) {
            println!(
                "apcie: survey: {d} {a:#x}+{l:#x} compatible {}",
                Compat(t.prop(node, "compatible"))
            );
        }
    }
    let mac = t
        .path("/chosen")
        .and_then(|c| t.prop(c, "mac-address-ethernet0"));
    println!(
        "apcie: survey: /chosen mac-address-ethernet0 [{}] HOPOS_APCIE_SURVEY_END",
        Words(mac.unwrap_or(&[]))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recipe_follows_the_compatible_or_the_knob() {
        let m4 = |c: &str| c == "apcie,t8132";
        let m5 = |c: &str| c == "apcie,t8142";
        let m6 = |c: &str| c == "apcie,t8152";
        let next = |c: &str| c == "apcie,t8162";
        assert_eq!(recipe(m4, ""), Some(T8132));
        assert_eq!(recipe(m5, ""), Some(T8142));
        assert_eq!(recipe(m6, ""), Some(T8152));
        assert_eq!(recipe(next, ""), None);
        assert_eq!(recipe(next, "t8142"), Some(T8142));
        assert_eq!(recipe(next, "nonsense"), None);
        // De M6: de M5 met 10 gedeelde vensters (de ADT van 29-11).
        assert_eq!(
            (T8152.shared_regs, T8152.idx_phy_ip, T8152.idx_axi),
            (10, 4, 5)
        );
        assert_eq!((T8152.phy_off, T8152.phy_run), (0x2_0000, 1 << 27));
        // De M4 blijft wat op 29-08 bewezen is.
        assert_eq!(
            (T8132.shared_regs, T8132.idx_phy_ip, T8132.idx_axi),
            (7, 3, 4)
        );
        assert_eq!((T8132.phy_off, T8132.phy_run), (0x8000, 0x200));
        assert_eq!((T8132.refclk_wait, T8132.gen4_clear), (false, false));
    }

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
    fn words_and_compat_print_short() {
        let w = [1u8, 0, 0, 0, 0xa5, 0, 0, 0];
        assert_eq!(format!("{}", Words(&w)), "1 a5");
        assert_eq!(
            format!("{}", Compat(Some(b"apcie,t8152\0apcie\0"))),
            "apcie,t8152|apcie"
        );
        assert_eq!(format!("{}", Compat(None)), "-");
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
