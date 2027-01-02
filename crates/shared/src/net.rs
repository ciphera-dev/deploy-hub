//! Classement des adresses IP sortantes, commun au SMTP du plan de controle
//! (`mail.rs`) et aux destinations de sauvegarde (`backups::ip_allowed`) :
//! une seule table a tenir (decision D2 de la tranche 4).

use std::net::{IpAddr, Ipv4Addr};

/// Adresse locale, privee, lien-local, ULA ou reservee : jamais un serveur
/// public valable (controle a l'enregistrement et a chaque connexion).
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || o[0] == 0
                // 100.64.0.0/10 (CGNAT), 198.18.0.0/15 (tests de debit),
                // 192.0.0.0/24 (IETF), 240.0.0.0/4 (reserve).
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            // 64:ff9b::/96 (NAT64) : l'IPv4 encapsulee decide.
            if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6].iter().all(|s| *s == 0) {
                let (a, b) = (seg[6].to_be_bytes(), seg[7].to_be_bytes());
                return is_private_ip(IpAddr::from([a[0], a[1], b[0], b[1]]));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                // ::/96 (IPv4 compatible, abandonne), ULA, lien-local, site-local.
                || seg[..6].iter().all(|s| *s == 0)
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
                || (seg[0] & 0xffc0) == 0xfec0
        }
    }
}

/// IPv4 encapsulee dans une IPv6 (`::ffff:a.b.c.d`, NAT64 `64:ff9b::/96`,
/// `::/96` abandonne), sinon l'adresse telle quelle.
fn embedded(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            let nat64 = seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6].iter().all(|s| *s == 0);
            let compatible = seg[..6].iter().all(|s| *s == 0);
            if nat64 || compatible {
                let (a, b) = (seg[6].to_be_bytes(), seg[7].to_be_bytes());
                IpAddr::V4(Ipv4Addr::new(a[0], a[1], b[0], b[1]))
            } else {
                IpAddr::V6(v6)
            }
        }
        v4 => v4,
    }
}

/// Bouclage, lien-local, non specifiee, multicast, diffusion ou `0/8`, y
/// compris sous forme encapsulee : jamais joignable, meme quand les adresses
/// privees sont admises (un MinIO du reseau local).
pub fn is_local_ip(ip: IpAddr) -> bool {
    match embedded(ip) {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.octets()[0] == 0
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_table_is_unchanged() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.0.1",
            "0.0.0.0",
            "100.64.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::8.8.8.8",
            "fd12::1",
            "fec0::1",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
        ] {
            assert!(is_private_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "239.1.1.1",
            "2606:4700::1111",
            "64:ff9b::808:808",
        ] {
            assert!(!is_private_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn local_addresses_include_encapsulated_forms() {
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "::127.0.0.1",
        ] {
            assert!(is_local_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "10.0.0.5",
            "192.168.1.1",
            "fd00::1",
            "1.1.1.1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_local_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
