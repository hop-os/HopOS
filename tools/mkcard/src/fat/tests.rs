//! De toetsen van de kaartbouwer: de 8.3-namen, de LFN, de geometrie en de
//! weigeringen. Byte voor byte tegen Go staat in `tests/go.rs`.

use super::*;

fn short(name: &str, seen: &mut HashSet<String>) -> (String, bool) {
    let (s, lfn) = short_name(name, seen).unwrap();
    (String::from_utf8(s.to_vec()).unwrap(), lfn)
}

fn card(size_mb: usize, start: usize) -> Card {
    Card {
        size_mb,
        start,
        label: "boot".to_owned(),
        vol_entry: false,
        hopfs: None,
    }
}

/// Het image van een schijf waar de machine van boot en hopfs op woont:
/// de tweede entry merkt het stuk van hopfs, op de eerste hele MiB achter
/// de bootpartitie, en de kern (`fw::mbr`) leest er precies dat venster
/// uit. De rest van het image is byte voor byte dat zonder `-hopfs`.
#[test]
fn the_hopfs_partition_is_what_the_kernel_reads() {
    use fw::mbr::{Place, hopfs_window};
    let plain = build(&card(64, 8192), &[], vec![file("config.txt", 100)]).unwrap();
    let secs = plain.len() / SECTOR - 8192;
    let first = (8192 + secs).next_multiple_of(2048);
    assert!(first >= 8192 + secs && first.is_multiple_of(2048));
    let disk = 500_118_192;
    for (h, blocks) in [
        (Hopfs::Rest, disk - first as u64),
        (Hopfs::Mb(1024), 1024 * 2048),
    ] {
        let c = Card {
            hopfs: Some(h),
            ..card(64, 8192)
        };
        let img = build(&c, &[], vec![file("config.txt", 100)]).unwrap();
        assert_eq!(
            img.len(),
            plain.len(),
            "the image ends at the boot partition"
        );
        assert_eq!(
            hopfs_window(&img[..512], disk),
            Ok(Place::Window {
                first: first as u64,
                blocks
            })
        );
        // De bootpartitie is de eerste entry, actief en FAT; de rest van
        // het image is ongewijzigd.
        let t = fw::mbr::parse(&img[..512]).unwrap();
        assert_eq!(t[0].map(|p| (p.kind, p.first)), Some((0x0C, 8192)));
        assert_eq!(t[1].map(|p| p.kind), Some(fw::mbr::TYPE_HOPFS));
        assert_eq!(HOPFS_TYPE, fw::mbr::TYPE_HOPFS);
        assert_eq!(HOPFS_REST as u32, fw::mbr::REST);
        assert_eq!(img[..462], plain[..462]);
        assert_eq!(img[478..], plain[478..]);
    }
    // Zonder `-hopfs` blijft de tweede sleuf leeg: de kern neemt dan de
    // hele schijf, zoals altijd.
    assert!(plain[462..510].iter().all(|&b| b == 0));
    assert_eq!(
        hopfs_window(&plain[..512], disk),
        Ok(Place::Whole(fw::mbr::Whole::NoHopfsPart))
    );
    // Een maat van 0 MB, of een die geen MBR telt, is geen image.
    for h in [Hopfs::Mb(0), Hopfs::Mb(4 << 20)] {
        let c = Card {
            hopfs: Some(h),
            ..card(64, 8192)
        };
        assert!(matches!(
            build(&c, &[], vec![file("a", 1)]),
            Err(Error::Hopfs { .. })
        ));
    }
}

fn file(name: &str, len: usize) -> File {
    File {
        name: name.to_owned(),
        data: vec![0x5A; len],
    }
}

#[test]
fn short_names_like_go() {
    let mut seen = HashSet::new();
    assert_eq!(
        short("config.txt", &mut seen),
        ("CONFIG  TXT".into(), false)
    );
    assert_eq!(short("extlinux", &mut seen), ("EXTLINUX   ".into(), false));
    assert_eq!(
        short("extlinux.conf", &mut seen),
        ("EXTLIN~1CON".into(), true)
    );
    assert_eq!(
        short("bcm2711-rpi-4-b.dtb", &mut seen),
        ("BCM271~1DTB".into(), true)
    );
    assert_eq!(
        short("bcm2712-rpi-5-b.dtb", &mut seen),
        ("BCM271~2DTB".into(), true)
    );
    // Geen extensie en te lang: de extensie wordt `_`, zoals Go.
    assert_eq!(
        short("averylongname", &mut seen),
        ("AVERYL~1_  ".into(), true)
    );
    // Twee punten: de stam tot de laatste punt, zonder de punt.
    assert_eq!(short("a.b.c", &mut seen), ("AB~1    C  ".into(), true));
    assert!(matches!(
        short_name("CONFIG.TXT", &mut seen),
        Err(Error::Collision { .. })
    ));
}

#[test]
fn lfn_of_thirteen_has_no_terminator() {
    let mut tbl = [0u8; 2 * ENTRY];
    write_lfn(&mut tbl, "extlinux.conf", b"EXTLIN~1CON");
    assert_eq!(tbl[0], 0x41);
    assert_eq!(tbl[11], 0x0F);
    // Het laatste teken op het laatste slot, en niets erachter.
    assert_eq!(&tbl[30..32], &[b'f', 0]);
    assert!(tbl[ENTRY..].iter().all(|&b| b == 0));
}

#[test]
fn lfn_pads_with_ffff() {
    let mut tbl = [0u8; 2 * ENTRY];
    write_lfn(&mut tbl, "bcm2711-rpi-4-b.dtb", b"BCM271~1DTB");
    // Twee entries, de laatste (bovenaan) met 0x40.
    assert_eq!(tbl[0], 0x42);
    assert_eq!(tbl[ENTRY], 0x01);
    // Dezelfde som in beide.
    assert_eq!(tbl[13], tbl[ENTRY + 13]);
    // 19 tekens: in de bovenste entry zes tekens, de nul, dan 0xFFFF.
    assert_eq!(&tbl[14..16], &[b'b', 0]);
    assert_eq!(&tbl[16..18], &[0, 0]);
    assert_eq!(&tbl[18..20], &[0xFF, 0xFF]);
}

#[test]
fn geometry_of_64_mb() {
    let g = geometry(64).unwrap();
    assert_eq!((g.secs, g.spf, g.clusters), (131_072, 128, 32_695));
    assert!(matches!(geometry(4), Err(Error::Clusters { .. })));
}

#[test]
fn empty_file_has_no_chain() {
    let img = build(&card(16, 1), &[], vec![file("empty", 0), file("one", 1)]).unwrap();
    let root = SECTOR + (RESERVED + NUM_FATS * geometry(16).unwrap().spf) * SECTOR;
    assert_eq!(&img[root + 26..root + 28], &[0, 0]);
    assert_eq!(&img[root + ENTRY + 26..root + ENTRY + 28], &[2, 0]);
}

#[test]
fn second_fat_is_a_copy() {
    let img = build(&card(16, 1), &[], vec![file("big.bin", 5000)]).unwrap();
    let spf = geometry(16).unwrap().spf * SECTOR;
    let fat0 = SECTOR + RESERVED * SECTOR;
    assert_eq!(img[fat0..fat0 + spf], img[fat0 + spf..fat0 + 2 * spf]);
    // De keten: 2 naar 3 naar 4 naar het einde.
    assert_eq!(&img[fat0 + 4..fat0 + 10], &[3, 0, 4, 0, 0xFF, 0xFF]);
}

#[test]
fn refusals() {
    let blob = |off, len| Blob {
        name: "b".to_owned(),
        off,
        data: vec![1; len],
    };
    assert!(matches!(
        build(&card(16, 8), &[blob(0, 1)], vec![file("f", 1)]),
        Err(Error::RawOverMbr { .. })
    ));
    assert!(matches!(
        build(&card(16, 8), &[blob(512, 4000)], vec![file("f", 1)]),
        Err(Error::RawInPartition { .. })
    ));
    assert!(matches!(
        build(&card(16, 1), &[], vec![file("a//b", 1)]),
        Err(Error::EmptyComponent { .. })
    ));
    assert!(matches!(
        build(&card(16, 1), &[], vec![file("huge", 17 << 20)]),
        Err(Error::Full { .. })
    ));
}
