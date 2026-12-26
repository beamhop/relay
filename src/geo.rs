//! Optional IP → location lookups from a GeoLite2 / DB-IP city database.
use std::net::IpAddr;
use std::path::Path;

pub struct Geo(Option<maxminddb::Reader<Vec<u8>>>);

pub struct Place {
    pub code: String,
    pub country: String,
    pub city: String,
    pub lat: f64,
    pub lon: f64,
}

impl Geo {
    pub fn open(path: Option<&Path>) -> Geo {
        Geo(path.and_then(|p| {
            maxminddb::Reader::open_readfile(p).map_err(|e| crate::log::error("geoip", &format!("{}: {e}", p.display()))).ok()
        }))
    }
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }
    pub fn lookup(&self, ip: IpAddr) -> Option<Place> {
        let c: maxminddb::geoip2::City = self.0.as_ref()?.lookup(ip).ok()?.decode().ok()??;
        Some(Place {
            code: c.country.iso_code?.to_string(),
            country: c.country.names.english.unwrap_or_default().to_string(),
            city: c.city.names.english.unwrap_or_default().to_string(),
            lat: c.location.latitude?,
            lon: c.location.longitude?,
        })
    }
    /// Key under which activity from this place is counted.
    pub fn key(&self, ip: IpAddr) -> Option<String> {
        let p = self.lookup(ip)?;
        Some(format!("{}\0{}\0{}\0{:.2}\0{:.2}", p.code, p.country, p.city, p.lat, p.lon))
    }
}
