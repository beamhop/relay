//! Optional IP → location lookups from a GeoLite2 / DB-IP city database.
use std::net::IpAddr;
use crate::config::Config;
use std::path::Path;
use std::sync::Arc;

type Db = maxminddb::Reader<memmap2::Mmap>;
pub struct Geo(arc_swap::ArcSwapOption<Db>);

pub struct Place {
    pub code: String,
    pub country: String,
    pub city: String,
    pub lat: f64,
    pub lon: f64,
}

/// Mapped rather than read: only the pages lookups touch take memory.
pub fn read(p: &Path) -> Result<Db, String> {
    let f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    // SAFETY: the file is only ever replaced by renaming another one over it
    let m = unsafe { memmap2::Mmap::map(&f) }.map_err(|e| e.to_string())?;
    let d = maxminddb::Reader::from_source(m).map_err(|e| e.to_string())?;
    if !d.metadata.database_type.contains("City") {
        return Err(format!("this is a {} database; a City one is needed", d.metadata.database_type));
    }
    Ok(d)
}

impl Geo {
    /// The one uploaded in the panel, else the configured one.
    pub fn open(c: &Config) -> Geo {
        let g = Geo(Default::default());
        g.reload(c);
        g
    }
    pub fn reload(&self, c: &Config) {
        let up = crate::server::geoip_path(c);
        let p = if up.exists() { Some(up) } else { c.geoip_db.clone() };
        self.0.store(p.and_then(|p| read(&p).map_err(|e| crate::log::error("geoip", &format!("{}: {e}", p.display()))).ok()).map(Arc::new));
    }
    pub fn enabled(&self) -> bool {
        self.0.load().is_some()
    }
    pub fn kind(&self) -> Option<String> {
        self.0.load().as_ref().map(|d| d.metadata.database_type.to_string())
    }
    /// When the data was put together.
    pub fn built(&self) -> Option<u64> {
        self.0.load().as_ref().map(|d| d.metadata.build_epoch)
    }
    pub fn lookup(&self, ip: IpAddr) -> Option<Place> {
        let db = self.0.load_full()?;
        let c: maxminddb::geoip2::City = db.lookup(ip).ok()?.decode().ok()??;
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
