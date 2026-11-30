//! Welke Apple-chip dit image is: de vaste getallen die niet uit de boom
//! mogen of kunnen komen, per chip één tabel, gekozen bij het bouwen
//! (feature `t8152`; zonder is het de t8132 van de M4).
//!
//! Waarom bij het bouwen en niet uit de ADT: de eerste regel op de console
//! komt vóór de MMU en vóór de boom (head.rs, Go 29-08), en de recepten
//! die alleen op de M4 gemeten zijn (de p-states, de SMC, de vaste
//! PCIe-adressen) horen op een andere chip niet stil mee te lopen. De ADT
//! zegt bij de boot welke chip het écht is (`/chosen` `chip-id`); wijkt die
//! af, dan zegt de bootregel het luid (`HOPOS_APPLE_CHIP_MISMATCH`).
//!
//! Afgekeken van m1n1 (`src/soc.h`, `src/smp.c`, `src/pmgr.c`, PR #679
//! "Add basic T8152 (M6) support", gemerged 27-09-2026): de vroege UART van
//! de t8152 op 0x3_3120_0000, de CPU-start op dezelfde PMGR-offset als de
//! t8112-familie, en de PMGR-functies onder `/arm-io/pmgr-child`
//! ([`crate::fwinfo::pmgr_path`]). De dockchannel van de t8152 staat daar
//! niet: die komt uit `HOPOS_APPLE_DOCK` (build.rs), en tot dan uit de ADT
//! zodra die gelezen is ([`crate::console::adopt_adt`]).

include!(concat!(env!("OUT_DIR"), "/dock.rs"));

/// De vaste getallen van één chip.
pub struct Chip {
    /// De SoC ("t8132").
    pub soc: &'static str,
    /// `/chosen` `chip-id` zoals de ADT hem draagt.
    pub chip_id: u32,
    /// De naam van het board voor de kern (`Board::NAME`).
    pub board: &'static str,
    /// De dockchannel voor de eerste regel; 0 = onbekend (dan alleen
    /// [`Chip::uart0`] tot de ADT gelezen is).
    pub dock: u64,
    /// De vroege Samsung-UART (m1n1 `EARLY_UART_BASE`).
    pub uart0: u64,
    /// Zijn de recepten van de M4 hier gemeten: de p-state-tune en zijn
    /// wachter, de SMC, de ANS. Op een nieuwe chip staan ze standaard dicht
    /// (`hopos.disk=on`, `hopos.pstate=E,P`, `hopos.smc=1` zetten ze aan).
    pub measured: bool,
    /// De ethernet-poort, als die op deze chip gemeten is; `None` = de
    /// probe meldt wat de ADT over de APCIe zegt en start geen NIC
    /// ([`crate::pcie::survey`]).
    pub eth: Option<Eth>,
    /// Hoe de p-states van deze chip werken.
    pub dvfs: Dvfs,
    /// De SPMI-generatie van de primaire PMU: dan zet de kern de
    /// boot-vlaggen van iBoot (`pmu.rs`), zoals macOS. `None` = niet.
    pub pmu: Option<crate::pmu::Gen>,
    /// De SRAM van de SMC als de ADT hem niet als `reg[1]` draagt: de M6
    /// (aurora `t8152-j873g.dts` `smc` reg-names "sram": 0x3_0de0_0000,
    /// 0x12_0000; de SMC legt zijn shared memory op 0x3_0de7_0000, 29-11).
    pub smc_sram: Option<(u64, u64)>,
    /// De SMC-sleutels van de CPU-die-sensoren (aurora's lijst per
    /// machine); leeg = geen thermometer.
    pub die_keys: &'static [&'static str],
    /// De modussleutel van fan 0 (aurora): `F0Md` op de M4, `F0md` op de M6.
    pub fan_mode: &'static str,
}

/// De p-states van een chip: waar de tabel begint, en of elk verzoek
/// geverifieerd en de boot-tune van de M4 gedaan wordt.
pub struct Dvfs {
    /// De stand van het eerste `voltage-states`-woord: 1 op de M4, 2 op de
    /// M6 (aurora `soc_t8152_info.min_pstate`: "ACC uses state 2 as the
    /// first OPP").
    pub first: u64,
    /// Wacht na elk verzoek tot BUSY af is en PS1 de gevraagde stand
    /// leest, hoogstens zoveel ns; 0 = niet wachten (de M4, Linux t8132).
    pub verify_ns: u64,
    /// De boot-tune van m1n1 (`wdt::pstate_tune`, APSC- en PLL-stappen).
    /// Op de M6 niet: "Do not use the older voltage or PLL initialization
    /// sequences" (aurora `apple-m6-cpu.rst`); alleen de knop.
    pub boot_tune: bool,
    /// Zijn de clusterblokken op deze chip gemeten: dan een knop zonder
    /// `hopos.pstate`.
    pub known: bool,
}

/// De vaste adressen van de ethernet-poort (zie `pcie.rs` voor de herkomst
/// van elk getal op de M4).
pub struct Eth {
    /// De ECAM van `/arm-io/apcie` (reg[0]).
    pub ecam: u64,
    /// Het 64-bit prefetch-venster, PCI-adres == CPU-adres.
    pub mmio: u64,
    /// De maat van dat venster.
    pub mmio_size: u64,
    /// Het poortnummer (`pci-bridgeN`), en het busnummer erachter.
    pub port: u8,
    /// Het poortregisterblok.
    pub port_base: u64,
    /// De PERST#-GPIO van de poort (ADT `function-perst`).
    pub perst_pin: u64,
    /// De DART van de poort.
    pub dart: u64,
    /// `/arm-io/gpio0`.
    pub gpio: u64,
    /// Een SID die de DART echt vertaalt, met een identity-map van de
    /// DMA-regio van de NIC (wint van `bypass_sid`). De M6: de DART van
    /// apcie2 neemt geen bypass aan (de bits blijven niet staan) en SID 16 is
    /// van de radio; aurora's Linux zet de ethernet op SID 1 met vertaling.
    pub iommu_sid: Option<u32>,
}

/// De Mac mini M4: alles GEMETEN 28-08 tot 19-09 (pcie.rs, console.rs).
#[cfg(not(feature = "t8152"))]
pub const CHIP: Chip = Chip {
    soc: "t8132",
    chip_id: 0x8132,
    board: "apple-m4",
    dock: match DOCK_BUILD {
        Some(d) => d,
        None => 0x3_8812_8000,
    },
    uart0: 0x3_ad20_0000,
    measured: true,
    dvfs: Dvfs {
        first: 1,
        verify_ns: 0,
        boot_tune: true,
        known: true,
    },
    pmu: Some(crate::pmu::GEN1),
    // aurora `t8132.dtsi` smc reg-names "sram".
    smc_sram: Some((0x3_8de0_0000, 0x10_0000)),
    fan_mode: "F0Md",
    // aurora `t8132-j604-hwmon-rails.dtsi` (dezelfde SoC): Te* E, Tp* P.
    die_keys: &[
        "Te04", "Te05", "Te06", "Te08", "Te09", "Te0A", "Te0G", "Te0H", "Te0I", "Te0R", "Te0S",
        "Te0T", "Te0U", "Te0V", "Te0W", "Te0X", "Tp00", "Tp01", "Tp02", "Tp04", "Tp05", "Tp06",
        "Tp08", "Tp09", "Tp0a", "Tp0A", "Tp0b", "Tp0c", "Tp0C", "Tp0d", "Tp0D", "Tp0e", "Tp0E",
        "Tp0f", "Tp0U", "Tp0V", "Tp0W", "Tp0X", "Tp0Y", "Tp0Z", "Tp1A", "Tp1B", "Tp1C", "Tp1E",
        "Tp1F", "Tp1G", "Tp1Q", "Tp1R", "Tp1S", "Tp3O", "Tp3P", "Tp3S", "Tp3T", "Tp3W", "Tp3X",
    ],
    eth: Some(Eth {
        ecam: 0x1c_b000_0000,
        mmio: 0xb_c000_0000,
        mmio_size: 0x2000_0000,
        port: 2,
        port_base: 0x4_9202_8000,
        perst_pin: 165,
        dart: 0x4_9200_0000,
        gpio: 0x3_9a00_0000,
        iommu_sid: None,
    }),
};

/// De Mac mini M6 (Mac18,5, J873g, macOS 27 build 26A425): alles uit de
/// ADT-dump van 29-11 (`ioreg -p IODeviceTree -r -n device-tree -l -x`),
/// vertaald via de `ranges` van `arm-io` (kind 0 → 0x2_0000_0000). Nog niet
/// op ijzer gedraaid: `measured` blijft dicht tot de eerste boot.
///
/// - dockchannel `dockchannel-uart` reg[0] 0x3_0812_8000 (de M4: 0x3_8812_8000);
///   uart0 0x3_3120_0000 (zoals m1n1 `EARLY_UART_BASE`);
/// - ethernet: `pci-bridge2/lan0`, 10ec:8125 rev 0x11 (de RTL8125-familie);
///   de apcie (`apcie,t8152`) heeft 28 reg-vensters, 10 gedeeld en 6 per
///   poort, dus poort 2 op reg[22] = 0x3_8a02_8000; `function-perst` =
///   gpio0 (phandle 0xca) pin 5; `dart-apcie2` 0x3_8a00_0000 is
///   `dart,gen3`, maar `first-bypass-sid` 16 en `bypass-16` zeggen dat SID
///   16 al bypass is; ECAM (reg[0]) en het 64-bit venster (`ranges`
///   0x43000000) zijn die van de M4; INTA wordt `interrupts` woord 2 (1587)
///   + 4.
#[cfg(feature = "t8152")]
pub const CHIP: Chip = Chip {
    soc: "t8152",
    chip_id: 0x8152,
    board: "apple-m6",
    dock: match DOCK_BUILD {
        Some(d) => d,
        None => 0x3_0812_8000,
    },
    uart0: 0x3_3120_0000,
    measured: true,
    // aurora linux `soc_t8152_info`: state 2 eerst, verify, 2000 µs; de
    // blokken op 0x2_10e2_0000 en 0x2_11e2_0000 (j873g.dts), wat
    // `cluster_base` uit de impl-regs ook geeft.
    dvfs: Dvfs {
        first: 2,
        verify_ns: 2_000_000,
        boot_tune: false,
        known: true,
    },
    pmu: Some(crate::pmu::GEN4),
    smc_sram: Some((0x3_0de0_0000, 0x12_0000)),
    fan_mode: "F0md",
    // aurora `t8152-j873-thermal.dtsi`: Te* de E-cluster, Tp* P en M.
    die_keys: &[
        "Te07", "Te08", "Te09", "Te0c", "Te0e", "Te0f", "Te0g", "Te0h", "Te0i", "Tp05", "Tp07",
        "Tp09", "Tp0A", "Tp0b", "Tp0d", "Tp0E", "Tp0g", "Tp0G", "Tp0I", "Tp0j", "Tp0L", "Tp0m",
        "Tp0o", "Tp0r", "Tp0t", "Tp0u", "Tp0w", "Tp0x", "Tp0y", "Tp0z",
    ],
    eth: Some(Eth {
        ecam: 0x1c_b000_0000,
        mmio: 0xb_c000_0000,
        mmio_size: 0x2000_0000,
        port: 2,
        port_base: 0x3_8a02_8000,
        perst_pin: 5,
        dart: 0x3_8a00_0000,
        gpio: 0x3_1a00_0000,
        iommu_sid: Some(1),
    }),
};

const _: () = {
    assert!(CHIP.uart0 != 0 && CHIP.uart0 < 512 << 30);
    assert!(CHIP.dock < 512 << 30);
};
