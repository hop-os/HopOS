//! De MBR van een schijf lezen: genoeg om één vraag te beantwoorden: waar
//! mag hopfs wonen op een schijf waar de machine ook van boot?
//!
//! De tegenhanger van [`crate::gpt`] voor de Pi's. Een CM5 zonder eMMC en
//! zonder kaartslot boot van zijn NVMe: de bootloader leest daar een
//! FAT-partitie uit een MBR, en hopfs mag die partitie en de tabel zelf
//! nooit raken. Waar `gpt` het grootste gat neemt (de schijf van een
//! ander), is het hier omgekeerd: de schijf is van ons, en het image dat
//! erop gaat (`tools/mkcard -hopfs`) MERKT het stuk van hopfs met een
//! eigen partitie van type [`TYPE_HOPFS`].
//!
//! De keuze ([`hopfs_window`]) is bewust smal:
//!
//! - geen MBR-handtekening, of blok 0 begint met de eigen kop van hopfs
//!   ([`HOPFS_MAGIC`]): de hele schijf, zoals altijd (de O6N, de Altra, een
//!   Pi met een kaart en de NVMe alleen als opslag);
//! - een MBR zonder hopfs-partitie: ook de hele schijf, zoals altijd. Een
//!   schijf van een ander is op een HopOS-node nooit beschermd geweest, en
//!   dit is niet de plek om dat stil te veranderen;
//! - een MBR met precies één hopfs-partitie die klopt: dat venster;
//! - een MBR met een hopfs-partitie die NIET klopt (twee ervan, buiten de
//!   schijf, over een andere partitie heen): een fout, nooit de hele
//!   schijf. Wie een venster vroeg, krijgt een venster of niets.
//!
//! Bewust minimaal, zoals `gpt`: vier primaire entries, geen uitgebreide
//! partities, geen schrijven. De LBA's zijn die van de schijf zelf (zijn
//! eigen blokmaat); de lezer kent geen schijf, de aanroeper geeft blok 0.

use crate::bytes::le32;
use core::fmt;

/// Het partitietype van het stuk van hopfs: 0xDA, "Non-FS data". Geen
/// besturingssysteem mount het, en geen ander gereedschap van ons zet het.
pub const TYPE_HOPFS: u8 = 0xDA;
/// De maat in een hopfs-entry die "tot het einde van de schijf" betekent:
/// het image weet niet hoe groot de schijf is waar het op landt.
pub const REST: u32 = u32::MAX;
/// De eerste bytes van een hopfs-metablok (`kern::hopfs`, daar getoetst):
/// staat dit op blok 0, dan is de schijf heel van hopfs en is wat op de
/// plek van de tabel staat geen tabel.
pub const HOPFS_MAGIC: &[u8; 8] = b"HOPFSv01";

/// Waar de vier entries beginnen, hun maat, en waar de handtekening staat.
const ENTRIES: usize = 446;
const ENTRY: usize = 16;
const SIGNATURE: usize = 510;

/// Eén gevulde entry.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Part {
    /// Het partitietype.
    pub kind: u8,
    /// De eerste LBA.
    pub first: u64,
    /// Het aantal blokken zoals het in de entry staat.
    pub sectors: u32,
}

impl Part {
    /// De LBA na de laatste, begrensd op `disk` blokken; [`REST`] is het
    /// einde van de schijf.
    fn end(&self, disk: u64) -> u64 {
        if self.sectors == REST {
            disk
        } else {
            self.first.saturating_add(u64::from(self.sectors))
        }
    }
}

/// De vier primaire entries; `None` = een lege sleuf.
pub type Table = [Option<Part>; 4];

/// Leest de tabel uit blok 0. `None` = geen MBR: een blok korter dan 512
/// bytes, geen 0x55AA op 510, of de kop van hopfs vooraan.
#[must_use]
pub fn parse(block0: &[u8]) -> Option<Table> {
    if block0.get(SIGNATURE..SIGNATURE + 2) != Some(&[0x55, 0xAA]) {
        return None;
    }
    if block0.starts_with(HOPFS_MAGIC) {
        return None;
    }
    let mut t: Table = [None; 4];
    for (i, slot) in t.iter_mut().enumerate() {
        let e = ENTRIES + i * ENTRY;
        let kind = *block0.get(e + 4)?;
        let (first, sectors) = (le32(block0, e + 8)?, le32(block0, e + 12)?);
        if kind != 0 && sectors != 0 {
            *slot = Some(Part {
                kind,
                first: u64::from(first),
                sectors,
            });
        }
    }
    Some(t)
}

/// Waarom hopfs de hele schijf krijgt.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Whole {
    /// Geen MBR op blok 0 (leeg, of hopfs zelf).
    NoTable,
    /// Een MBR, maar geen partitie van type [`TYPE_HOPFS`].
    NoHopfsPart,
}

/// Waar hopfs mag wonen.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Place {
    /// De hele schijf.
    Whole(Whole),
    /// Het venster van de hopfs-partitie: eerste blok en aantal.
    Window {
        /// Het eerste blok.
        first: u64,
        /// Het aantal blokken.
        blocks: u64,
    },
}

/// Waarom een gevraagd venster er niet komt.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Error {
    /// Meer dan één hopfs-partitie.
    Twice,
    /// De partitie begint op blok 0 (over de tabel), op of na het einde
    /// van de schijf, of eindigt (met een expliciete maat) erna.
    OffDisk {
        /// De eerste LBA.
        first: u64,
        /// De maat uit de entry.
        sectors: u32,
        /// De blokken van de schijf.
        disk: u64,
    },
    /// De partitie ligt over een andere heen.
    Overlap {
        /// Het type van de andere.
        kind: u8,
        /// Zijn eerste LBA.
        first: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Twice => f.write_str("mbr: more than one hopfs partition (type 0xda)"),
            Self::OffDisk {
                first,
                sectors,
                disk,
            } => write!(
                f,
                "mbr: the hopfs partition (LBA {first}, {sectors} blocks) does not lie on this disk of {disk} blocks"
            ),
            Self::Overlap { kind, first } => write!(
                f,
                "mbr: the hopfs partition overlaps the partition of type {kind:#04x} at LBA {first}"
            ),
        }
    }
}

/// Kiest waar hopfs woont op een schijf van `disk` blokken met dit blok 0
/// (de regels staan bovenaan deze module).
pub fn hopfs_window(block0: &[u8], disk: u64) -> Result<Place, Error> {
    let Some(t) = parse(block0) else {
        return Ok(Place::Whole(Whole::NoTable));
    };
    let mut own = t.iter().flatten().filter(|p| p.kind == TYPE_HOPFS);
    let Some(h) = own.next() else {
        return Ok(Place::Whole(Whole::NoHopfsPart));
    };
    if own.next().is_some() {
        return Err(Error::Twice);
    }
    let end = h.end(disk);
    if h.first == 0 || h.first >= disk || end > disk {
        return Err(Error::OffDisk {
            first: h.first,
            sectors: h.sectors,
            disk,
        });
    }
    if let Some(o) = t
        .iter()
        .flatten()
        .find(|o| o.kind != TYPE_HOPFS && o.first < end && h.first < o.end(disk))
    {
        return Err(Error::Overlap {
            kind: o.kind,
            first: o.first,
        });
    }
    Ok(Place::Window {
        first: h.first,
        blocks: end - h.first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Een blok 0 met deze entries (type, eerste LBA, maat) en de
    /// handtekening.
    fn mbr(parts: &[(u8, u32, u32)]) -> [u8; 512] {
        let mut b = [0u8; 512];
        for (i, &(kind, first, sectors)) in parts.iter().enumerate() {
            let e = ENTRIES + i * ENTRY;
            b[e + 4] = kind;
            b[e + 8..e + 12].copy_from_slice(&first.to_le_bytes());
            b[e + 12..e + 16].copy_from_slice(&sectors.to_le_bytes());
        }
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    /// De schijf van de toetsen: 256 GB in blokken van 512.
    const DISK: u64 = 500_118_192;
    /// De bootpartitie van `image/raspi.sh`: 64 MB vanaf LBA 8192.
    const BOOT: (u8, u32, u32) = (0x0C, 8192, 131_072);

    #[test]
    fn no_table_is_the_whole_disk() {
        // Een lege schijf, een blok zonder handtekening, een te kort blok.
        assert_eq!(parse(&[0; 512]), None);
        assert_eq!(parse(&[0xff; 100]), None);
        for b in [&[0u8; 512][..], &[0u8; 4096], &[]] {
            assert_eq!(hopfs_window(b, DISK), Ok(Place::Whole(Whole::NoTable)));
        }
    }

    /// Een schijf die heel van hopfs is, heeft zijn kop op blok 0. Wat er
    /// dan op de plek van de tabel staat is data, ook als het op een tabel
    /// met een hopfs-partitie lijkt.
    #[test]
    fn the_hopfs_head_on_block_0_is_never_a_table() {
        let mut b = mbr(&[BOOT, (TYPE_HOPFS, 139_264, REST)]);
        b[..8].copy_from_slice(HOPFS_MAGIC);
        assert_eq!(parse(&b), None);
        assert_eq!(hopfs_window(&b, DISK), Ok(Place::Whole(Whole::NoTable)));
    }

    /// De schijf van een ander (een FAT en een Linux-partitie, of de
    /// beschermende MBR van een GPT): geen hopfs-partitie, dus zoals altijd
    /// de hele schijf.
    #[test]
    fn a_table_without_a_hopfs_partition_is_the_whole_disk_as_before() {
        for parts in [
            &[BOOT][..],
            &[BOOT, (0x83, 139_264, 1_000_000)],
            &[(0xEE, 1, REST)],
            &[],
        ] {
            assert_eq!(
                hopfs_window(&mbr(parts), DISK),
                Ok(Place::Whole(Whole::NoHopfsPart))
            );
        }
        // Een entry met maat 0 of type 0 is een lege sleuf.
        let t = parse(&mbr(&[(TYPE_HOPFS, 8192, 0), (0, 8192, 100)])).unwrap();
        assert_eq!(t, [None; 4]);
    }

    /// Het image van `mkcard -hopfs rest`: de bootpartitie en daarachter
    /// het venster tot het einde van déze schijf.
    #[test]
    fn rest_runs_to_the_end_of_the_disk() {
        let b = mbr(&[BOOT, (TYPE_HOPFS, 139_264, REST)]);
        assert_eq!(
            parse(&b).unwrap()[1],
            Some(Part {
                kind: TYPE_HOPFS,
                first: 139_264,
                sectors: REST
            })
        );
        assert_eq!(
            hopfs_window(&b, DISK),
            Ok(Place::Window {
                first: 139_264,
                blocks: DISK - 139_264
            })
        );
        // Ook op een schijf boven de 2 TiB die een MBR kan tellen.
        let big = 8u64 << 32;
        assert_eq!(
            hopfs_window(&b, big),
            Ok(Place::Window {
                first: 139_264,
                blocks: big - 139_264
            })
        );
    }

    /// Een expliciete maat is die maat, in welke sleuf de entry ook staat,
    /// en hij mag precies op het einde van de schijf eindigen.
    #[test]
    fn an_explicit_size_is_that_size() {
        let b = mbr(&[(TYPE_HOPFS, 139_264, 2_097_152), BOOT]);
        assert_eq!(
            hopfs_window(&b, DISK),
            Ok(Place::Window {
                first: 139_264,
                blocks: 2_097_152
            })
        );
        let fits = mbr(&[BOOT, (TYPE_HOPFS, 139_264, 1000)]);
        assert_eq!(
            hopfs_window(&fits, 140_264),
            Ok(Place::Window {
                first: 139_264,
                blocks: 1000
            })
        );
    }

    /// Wie een venster vroeg en er geen kan krijgen, krijgt een fout: nooit
    /// stil de hele schijf, want daar staat de bootpartitie op.
    #[test]
    fn a_wrong_hopfs_partition_is_an_error_never_the_whole_disk() {
        let two = mbr(&[
            BOOT,
            (TYPE_HOPFS, 139_264, 1000),
            (TYPE_HOPFS, 200_000, REST),
        ]);
        assert_eq!(hopfs_window(&two, DISK), Err(Error::Twice));
        // Over de tabel, voorbij de schijf, of met een maat die er niet op
        // past.
        for (first, sectors, disk) in [
            (0, 1000, DISK),
            (139_264, REST, 139_264),
            (139_264, REST, 1000),
            (139_264, 1001, 140_264),
        ] {
            assert_eq!(
                hopfs_window(&mbr(&[BOOT, (TYPE_HOPFS, first, sectors)]), disk),
                Err(Error::OffDisk {
                    first: u64::from(first),
                    sectors,
                    disk
                }),
                "{first}+{sectors} on {disk}"
            );
        }
        // Over de bootpartitie heen: van voren, van achteren, eromheen.
        for (first, sectors) in [(8192, REST), (139_263, REST), (1, 8192), (1, REST)] {
            assert_eq!(
                hopfs_window(&mbr(&[BOOT, (TYPE_HOPFS, first, sectors)]), DISK),
                Err(Error::Overlap {
                    kind: 0x0C,
                    first: 8192
                }),
                "{first}+{sectors}"
            );
        }
        // Precies ervoor en precies erachter mag.
        assert!(hopfs_window(&mbr(&[BOOT, (TYPE_HOPFS, 1, 8191)]), DISK).is_ok());
        assert!(hopfs_window(&mbr(&[BOOT, (TYPE_HOPFS, 139_264, 1)]), DISK).is_ok());
    }
}
