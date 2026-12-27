//! The SANE option model, seen the way eSCL needs to see it.
//!
//! Upstream derives everything here once, at startup, from a live device:
//! resolution range from `resolution`, geometry from the four scan-area
//! options converted to pixels at 300 dpi, color modes from the strings
//! `mode` allows. A backend is allowed to omit the scan-area options, so the
//! A4 fallback is not a convenience — SANE requires it to work anyway.

use crate::uuid::Uuid;
use crate::xml::{Writer, NS_PWG, NS_SCAN};
use airsane_config::ScannerOptions;
use airsane_mdns::Service;
use airsane_sane::{Constraint, DeviceInfo, OptionDescriptor, Unit, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const MIME_PDF: &str = "application/pdf";
pub const MIME_JPEG: &str = "image/jpeg";
pub const MIME_PNG: &str = "image/png";
pub const MIME_TIFF: &str = "image/tiff";

/// DPI that eSCL expresses page sizes in, per the PWG spec.
const REFERENCE_DPI: f64 = 300.0;
/// A4/US-Letter, used when a backend exposes no scan-area options at all.
const FALLBACK_WIDTH_MM: f64 = 216.0;
const FALLBACK_HEIGHT_MM: f64 = 297.0;

/// Everything the eSCL layer needs from a device, copied out of the worker
/// thread so the XML can be rendered without touching SANE. `values` carries the
/// settings in effect when the descriptors were read, which the `PIXEL` geometry
/// conversion needs.
#[derive(Clone, Debug)]
pub struct Model {
    pub info: DeviceInfo,
    pub options: Vec<OptionDescriptor>,
    pub values: Vec<(String, Value)>,
}

impl Model {
    pub fn new(info: DeviceInfo, options: Vec<OptionDescriptor>) -> Model {
        Model {
            info,
            options,
            values: Vec::new(),
        }
    }

    pub fn with_values(mut self, values: Vec<(String, Value)>) -> Model {
        self.values = values;
        self
    }

    pub fn option(&self, name: &str) -> Option<&OptionDescriptor> {
        self.options.iter().find(|o| o.name == name)
    }

    pub(crate) fn value(&self, name: &str) -> Option<f64> {        self.values
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.as_f64())
    }

    /// The strings a string-listed option allows, e.g. the values of `mode`.
    fn allowed(&self, name: &str) -> Vec<String> {
        match self.option(name).map(|o| &o.constraint) {
            Some(Constraint::Strings(values)) => values.clone(),
            Some(Constraint::Values(values)) => values.iter().map(|v| v.display()).collect(),
            _ => Vec::new(),
        }
    }

    fn range(&self, name: &str) -> Option<(f64, f64, f64)> {
        let option = self.option(name)?;
        match &option.constraint {
            Constraint::Range { min, max, quant } => Some((
                min.as_f64()?,
                max.as_f64()?,
                quant.as_ref().and_then(Value::as_f64).unwrap_or(1.0),
            )),
            _ => None,
        }
    }
}

/// One of the physical feeding paths a scanner offers.
#[derive(Debug, Clone)]
pub struct InputSource {
    /// The `source` option value this geometry belongs to.
    pub name: Option<String>,
    pub min_width: f64,
    pub max_width: f64,
    pub min_height: f64,
    pub max_height: f64,
    pub max_physical_width: f64,
    pub max_physical_height: f64,
    pub max_optical_x: f64,
    pub max_optical_y: f64,
    pub bits: u32,
    pub intents: Vec<&'static str>,
}

/// The four scan-area options, with their units checked against each other.
struct ScanArea {
    unit: Unit,
    tl_x: (f64, f64),
    tl_y: (f64, f64),
    br_x: (f64, f64),
    br_y: (f64, f64),
}

impl InputSource {
    /// `InputSource::init`, including the conversion to pixels at 300 dpi.
    /// `None` is the upstream error return: units that disagree, or a scan-area
    /// unit this daemon does not know how to scale.
    fn measure(model: &Model, name: Option<String>) -> Option<InputSource> {
        let mut source = InputSource {
            name,
            min_width: 0.0,
            // "Defaults in case TL_X etc are not defined ... SANE requests that
            // backends must work in the absence of those options."
            max_width: FALLBACK_WIDTH_MM,
            min_height: 0.0,
            max_height: FALLBACK_HEIGHT_MM,
            max_physical_width: FALLBACK_WIDTH_MM,
            max_physical_height: FALLBACK_HEIGHT_MM,
            max_optical_x: 0.0,
            max_optical_y: 0.0,
            bits: 8,
            intents: Vec::new(),
        };

        if let Some((_, max, _)) = model.range("bit-depth") {
            source.bits = max as u32;
        }

        let unit = match ScanArea::read(model) {
            Some(area) => {
                source.min_width = (area.br_x.0 - area.tl_x.1).max(0.0);
                source.max_width = area.br_x.1 - area.tl_x.0;
                source.max_physical_width = area.br_x.1;
                source.min_height = (area.br_y.0 - area.tl_y.1).max(0.0);
                source.max_height = area.br_y.1 - area.tl_y.0;
                source.max_physical_height = area.br_y.1;
                area.unit
            }
            None => Unit::Mm,
        };

        // eSCL expresses sizes in terms of pixels at 300 dpi. A backend that
        // measures the scan area in pixels is scaling by its *current*
        // resolution, not the reference one.
        let f = match unit {
            Unit::Mm => REFERENCE_DPI / 25.4,
            Unit::Pixel => {
                let dpi = model.value("resolution").filter(|v| *v > 0.0)?;
                REFERENCE_DPI / dpi
            }
            _ => return None,
        };
        for value in [
            &mut source.min_width,
            &mut source.max_width,
            &mut source.min_height,
            &mut source.max_height,
            &mut source.max_physical_width,
            &mut source.max_physical_height,
        ] {
            *value = (*value * f + 0.5).floor();
        }

        // "SANE requires that either SANE_NAME_SCAN_RESOLUTION or the pair of
        // X/Y resolution exist and be active."
        match model.range("resolution") {
            Some((_, max, _)) => {
                source.max_optical_x = max;
                source.max_optical_y = max;
            }
            None => {
                let (_, x, _) = model.range("x-resolution")?;
                let (_, y, _) = model.range("y-resolution")?;
                source.max_optical_x = x;
                source.max_optical_y = y;
            }
        }
        Some(source)
    }
}

impl ScanArea {
    fn read(model: &Model) -> Option<ScanArea> {
        let names = ["tl-x", "tl-y", "br-x", "br-y"];
        let unit = model.option(names[0])?.unit;
        let mut bounds = Vec::with_capacity(4);
        for name in names {
            let option = model.option(name)?;
            if option.unit != unit {
                return None;
            }
            let (min, max, _) = model.range(name)?;
            bounds.push((min, max));
        }
        Some(ScanArea {
            unit,
            tl_x: bounds[0],
            tl_y: bounds[1],
            br_x: bounds[2],
            br_y: bounds[3],
        })
    }
}

/// A scanner as it is advertised over eSCL.
#[derive(Debug)]
pub struct Scanner {
    model: Model,
    base_path: String,
    make_and_model: String,
    stable_name: String,
    uuid: Uuid,
    /// `/eSCL` for the first scanner, `/<uuid>` for the rest — the layout the
    /// `rs=` TXT record and every document URL are built from.
    uri: String,
    formats: Vec<String>,
    color_modes: Vec<String>,
    txt_color_spaces: Vec<String>,
    input_sources: Vec<String>,
    platen: Option<InputSource>,
    adf_simplex: Option<InputSource>,
    adf_duplex: Option<InputSource>,
    res_min: f64,
    res_max: f64,
    res_step: f64,
    discrete: Vec<f64>,
    gray_mode: Option<String>,
    color_mode: Option<String>,
    admin_url: Option<String>,
    icon_url: Option<String>,
    /// What `options.conf` says about this device. Kept on the scanner because the
    /// job that writes it, and the record that announces it, are both answered from
    /// here.
    options: ScannerOptions,
    /// The icon the file names, read once at startup. Upstream opens it per request
    /// (`server.cpp:597`); a shared vector is the same answer without the disk in
    /// the middle of a scan.
    icon: Option<Arc<Vec<u8>>>,
}

impl Scanner {
    /// `Err` gives the reason the way upstream refuses a device it cannot
    /// describe: no `resolution` option, or scan-area options whose units
    /// disagree. `instance` is upstream's collision counter, starting at one, so
    /// that two identical devices do not end up with the same UUID.
    pub fn new(model: Model, base_path: &str, instance: u32) -> Result<Scanner, String> {
        let make_and_model = format!("{} {}", model.info.vendor, product_name(&model.info.model));
        let stable_name = stable_unique_name(&model.info.name, &make_and_model, instance);
        let uuid = Uuid::of(&stable_name);

        let (res_min, res_max, res_step) = model
            .range("resolution")
            .ok_or_else(|| format!("missing SANE parameter: resolution ({} is not usable)", model.info.name))?;
        // The mopria client assumes discrete resolutions, so upstream lists the
        // doubled series whenever the backend only gives a range.
        let discrete = match model.allowed("resolution").is_empty() {
            true => discretize(res_min, res_max, res_step),
            false => Vec::new(),
        };

        let modes = model.allowed("mode");
        let gray_mode = find_gray_name(&modes);
        let color_mode = find_color_name(&modes);
        let mut txt_color_spaces = Vec::new();
        let mut color_modes = Vec::new();
        if gray_mode.is_some() {
            txt_color_spaces.push("grayscale".to_string());
            color_modes.push("Grayscale8".to_string());
        }
        if color_mode.is_some() {
            txt_color_spaces.push("color".to_string());
            color_modes.push("RGB24".to_string());
        }
        if txt_color_spaces.is_empty() {
            // "make sure we have at least one scan mode"
            txt_color_spaces.push("grayscale".to_string());
            color_modes.push("Grayscale8".to_string());
        }

        let sources = model.allowed("source");
        let flatbed = find_flatbed_name(&sources);
        let adf_simplex_name = find_adf_simplex_name(&sources);
        let adf_duplex_name = find_adf_duplex_name(&sources);

        let mut input_sources = Vec::new();
        let mut platen = None;
        let mut adf_simplex = None;
        let mut adf_duplex = None;
        let mut bits = 8u32;

        if adf_simplex_name.is_some() || adf_duplex_name.is_some() {
            input_sources.push("Feeder".to_string());
        }
        // A device with no `source` option still has a flatbed; upstream names
        // it "-" and leaves the option alone.
        if flatbed.is_some() || (adf_simplex_name.is_none() && adf_duplex_name.is_none()) {
            input_sources.push("Platen".to_string());
            platen = InputSource::measure(&model, flatbed.clone());
            if let Some(p) = &mut platen {
                p.intents = vec!["Preview", "TextAndGraphic", "Photo"];
                bits = bits.max(p.bits);
            }
        }
        if let Some(name) = &adf_simplex_name {
            adf_simplex = InputSource::measure(&model, Some(name.clone()));
            if let Some(a) = &mut adf_simplex {
                a.intents = vec!["TextAndGraphic", "Photo"];
                bits = bits.max(a.bits);
            }
        }
        if let Some(name) = &adf_duplex_name {
            adf_duplex = InputSource::measure(&model, Some(name.clone()));
            if let Some(a) = &mut adf_duplex {
                a.intents = vec!["TextAndGraphic", "Photo"];
                bits = bits.max(a.bits);
            }
        }
        if platen.is_none() && adf_simplex.is_none() && adf_duplex.is_none() {
            return Err(format!(
                "no usable input source for {}",
                model.info.name
            ));
        }

        // Sixteen-bit modes are only advertised once some source reaches them.
        if bits == 16 {
            if color_modes.iter().any(|m| m == "Grayscale8") {
                color_modes.push("Grayscale16".to_string());
            }
            if color_modes.iter().any(|m| m == "RGB24") {
                color_modes.push("RGB48".to_string());
            }
        }

        Ok(Scanner {
            base_path: trim_slash(base_path),
            model,
            make_and_model,
            stable_name,
            uuid,
            uri: String::new(),
            formats: vec![
                MIME_PDF.into(),
                MIME_JPEG.into(),
                MIME_PNG.into(),
                MIME_TIFF.into(),
            ],
            color_modes,
            txt_color_spaces,
            input_sources,
            platen,
            adf_simplex,
            adf_duplex,
            res_min,
            res_max,
            res_step,
            discrete,
            gray_mode,
            color_mode,
            admin_url: None,
            icon_url: None,
            // `Server::build` puts the real ones in, once it knows which device
            // this is: the file matches on the name, and the name is not needed to
            // describe the modes.
            options: ScannerOptions::default(),
            icon: None,
        })
    }

    /// The first scanner answers at the compatible path; later ones move under
    /// their own UUID so two devices can coexist.
    pub fn set_uri(&mut self, index: usize) {
        self.uri = if index == 0 {
            "/eSCL".to_string()
        } else {
            format!("/{}", self.uuid.text())
        };
    }

    pub fn set_admin_url(&mut self, url: &str) {
        self.admin_url = Some(url.to_string());
    }

    pub fn set_icon_url(&mut self, url: &str) {
        self.icon_url = Some(url.to_string());
    }

    /// What `options.conf` says about this device, and the icon it names.
    pub fn set_options(&mut self, options: ScannerOptions, icon: Option<Arc<Vec<u8>>>) {
        self.options = options;
        self.icon = icon;
    }

    pub fn options(&self) -> &ScannerOptions {
        &self.options
    }

    pub fn icon(&self) -> Option<&[u8]> {
        self.icon.as_deref().map(|png| &png[..])
    }

    pub fn device_name(&self) -> &str {
        &self.model.info.name
    }

    /// The descriptors a ticket is matched against, which is what a job needs
    /// after it has moved the device's options.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The identity of one scan of this scanner: upstream folds the scanner's own
    /// UUID, the clock and a counter into a UUID, and the result is the last
    /// segment of the job URL.
    pub fn job_id(&self, seconds: u64, counter: u64) -> String {
        Uuid::job(&self.uuid, seconds, counter).text()
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn path(&self) -> String {
        format!("{}{}", self.base_path, self.uri)
    }

    pub fn make_and_model(&self) -> &str {
        &self.make_and_model
    }

    pub fn stable_name(&self) -> &str {
        &self.stable_name
    }

    pub fn uuid(&self) -> String {
        self.uuid.text()
    }

    pub fn document_formats(&self) -> &[String] {
        &self.formats
    }

    pub fn color_modes(&self) -> &[String] {
        &self.color_modes
    }

    pub fn txt_color_spaces(&self) -> &[String] {
        &self.txt_color_spaces
    }

    pub fn input_sources(&self) -> &[String] {
        &self.input_sources
    }

    pub fn has_adf(&self) -> bool {
        self.adf_simplex.is_some()
    }

    /// The coarsest resolution the device has, which is what a preview is taken at.
    pub fn res_min(&self) -> f64 {
        self.res_min
    }

    /// The resolutions worth offering, in the order upstream's page lists them
    /// (`scannerpage.cpp:146-150`): the lowest the device reaches, then 300, 600 and
    /// 1200 as far as it goes. A device that stops at 150 gets one choice rather than a
    /// list of settings it will refuse, and one that cannot go below 350 is not offered
    /// 300 — the reference settings only count when the range actually covers them.
    pub fn form_resolutions(&self) -> Vec<f64> {
        let mut out = vec![self.res_min];
        for step in [300.0, 600.0, 1200.0] {
            if self.res_max >= step && self.res_min <= step && !out.contains(&step) {
                out.push(step);
            }
        }
        out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        out
    }

    /// The resolution a request that names none is answered with: 300 dpi where the device
    /// reaches it, because that is what upstream's page was written to send, and the nearest
    /// setting it does have otherwise. A default the backend refuses is a note in the log and
    /// a scan at someone else's resolution.
    pub fn default_resolution(&self) -> f64 {
        *self
            .form_resolutions()
            .iter()
            .min_by(|a, b| {
                (*a - 300.0)
                    .abs()
                    .partial_cmp(&(*b - 300.0).abs())
                    .unwrap_or(Ordering::Equal)
            })
            .unwrap_or(&300.0)
    }

    /// The largest area any feeding path covers, in the pixels at 300 dpi that eSCL
    /// names a page in — `Scanner::maxWidthPx300dpi` and its height.
    pub fn glass_px300(&self) -> (f64, f64) {
        let mut best = (0.0f64, 0.0f64);
        for source in [&self.platen, &self.adf_simplex, &self.adf_duplex]
            .into_iter()
            .flatten()
        {
            best.0 = best.0.max(source.max_width);
            best.1 = best.1.max(source.max_height);
        }
        best
    }

    /// The `_uscan._tcp` record a client finds this scanner by, key for key from
    /// `Server::buildMdnsService` (`server/server.cpp:472`).
    ///
    /// `note` is the short hostname, which is what upstream writes when a scanner
    /// has no note of its own — the per-scanner note is an `airsane.conf` setting
    /// and belongs to M6. The three keys upstream leaves out when the list is empty
    /// (`pdl`, `cs`, `is`) are left out here, and `duplex` is always present: it is
    /// `F` rather than absent on a flatbed-only device, which is what a client
    /// reads.
    pub fn mdns_service(&self, port: u16, note: &str, secure: bool) -> Service {
        let mut txt = BTreeMap::new();
        txt.insert("txtvers".to_string(), "1".to_string());
        txt.insert("vers".to_string(), "2.0".to_string());
        if !self.formats.is_empty() {
            txt.insert("pdl".to_string(), self.formats.join(","));
        }
        txt.insert("ty".to_string(), self.make_and_model.clone());
        // `note`/`location` in options.conf, and the hostname where the file says
        // nothing — upstream's `Scanner::note()` falls back to the same thing.
        txt.insert(
            "note".to_string(),
            self.options.note.as_deref().unwrap_or(note).to_string(),
        );
        txt.insert("uuid".to_string(), self.uuid.text());
        // `rs=` is a path without its leading slash, so that a client can join it
        // to the host it already has.
        txt.insert(
            "rs".to_string(),
            self.uri.strip_prefix('/').unwrap_or(&self.uri).to_string(),
        );
        if !self.txt_color_spaces.is_empty() {
            txt.insert("cs".to_string(), self.txt_color_spaces.join(","));
        }
        let mut sources = Vec::new();
        if self.platen.is_some() {
            sources.push("platen");
        }
        if self.adf_simplex.is_some() {
            sources.push("adf");
        }
        if !sources.is_empty() {
            txt.insert("is".to_string(), sources.join(","));
        }
        txt.insert(
            "duplex".to_string(),
            if self.adf_duplex.is_some() { "T" } else { "F" }.to_string(),
        );
        if let Some(url) = &self.admin_url {
            txt.insert("adminurl".to_string(), url.clone());
        }
        if let Some(url) = &self.icon_url {
            txt.insert("representation".to_string(), url.clone());
        }
        Service {
            instance: self.make_and_model.clone(),
            secure,
            port,
            txt,
        }
    }

    pub fn scan_mode(&self, intent: &str) -> Option<&str> {
        match intent {
            "Photo" | "TextAndGraphic" if self.color_mode.is_some() => self.color_mode.as_deref(),
            _ => self.gray_mode.as_deref().or(self.color_mode.as_deref()),
        }
    }

    /// `writeScannerStatusXml`: the state of the device, then one block per live
    /// job. A client that is waiting for a page polls this, so the job list is how
    /// it learns the scan is moving rather than stuck.
    pub fn status_xml(&self, state: &str, jobs: &[crate::scan::JobInfo]) -> String {
        let mut w = Writer::new();
        w.decl();
        w.open(&root_tag("scan:ScannerStatus"));
        w.raw("pwg:Version", "2.0");
        w.raw("pwg:State", state);
        w.open("scan:Jobs");
        for job in jobs {
            w.open("scan:JobInfo");
            w.raw("pwg:JobUri", &job.uri);
            w.raw("pwg:JobUuid", &job.uuid);
            w.raw("scan:Age", &job.age.to_string());
            w.raw("pwg:JobState", job.state);
            w.raw("pwg:ImagesCompleted", &job.images.to_string());
            w.open("pwg:JobStateReasons");
            w.raw("pwg:JobStateReason", job.reason);
            w.close("pwg:JobStateReasons");
            w.close("scan:JobInfo");
        }
        w.close("scan:Jobs");
        w.close("scan:ScannerStatus");
        w.text()
    }

    /// `writeScannerCapabilitiesXml`.
    pub fn capabilities_xml(&self) -> String {
        let mut w = Writer::new();
        w.decl();
        w.open(&root_tag("scan:ScannerCapabilities"));
        w.raw("pwg:Version", "2.0");
        w.elem("pwg:MakeAndModel", &self.make_and_model);
        w.raw("pwg:SerialNumber", "1.0");
        w.raw("scan:UUID", &self.uuid.text());
        if let Some(url) = &self.admin_url {
            w.raw("scan:AdminURI", url);
        }
        if let Some(url) = &self.icon_url {
            w.raw("scan:IconURI", url);
        }
        if let Some(platen) = &self.platen {
            w.open("scan:Platen");
            w.open("scan:PlatenInputCaps");
            self.write_input_caps(&mut w, platen);
            w.close("scan:PlatenInputCaps");
            w.close("scan:Platen");
        }
        if let Some(adf) = &self.adf_simplex {
            w.open("scan:Adf");
            w.open("scan:AdfSimplexInputCaps");
            self.write_input_caps(&mut w, adf);
            w.close("scan:AdfSimplexInputCaps");
            if self.adf_duplex.is_some() {
                w.open("scan:AdfDuplexInputCaps");
                if let Some(duplex) = &self.adf_duplex {
                    self.write_input_caps(&mut w, duplex);
                }
                w.close("scan:AdfDuplexInputCaps");
            }
            w.open("scan:AdfOptions");
            if self.adf_duplex.is_some() {
                w.raw("scan:AdfOption", "Duplex");
            }
            w.close("scan:AdfOptions");
            w.close("scan:Adf");
        }
        w.close("scan:ScannerCapabilities");
        w.text()
    }

    fn write_input_caps(&self, w: &mut Writer, source: &InputSource) {
        w.raw("scan:MinWidth", &num(source.min_width));
        w.raw("scan:MinHeight", &num(source.min_height));
        w.raw("scan:MaxWidth", &num(source.max_width));
        w.raw("scan:MaxHeight", &num(source.max_height));
        w.raw("scan:MaxPhysicalWidth", &num(source.max_physical_width));
        w.raw("scan:MaxPhysicalHeight", &num(source.max_physical_height));
        w.raw("scan:MaxOpticalXResolution", &num(source.max_optical_x));
        w.raw("scan:MaxOpticalYResolution", &num(source.max_optical_y));
        w.raw("scan:MaxScanRegions", "1");
        w.open("scan:SettingProfiles");
        self.write_setting_profile(w, source.bits);
        w.close("scan:SettingProfiles");
        w.open("scan:SupportedIntents");
        for intent in &source.intents {
            w.raw("scan:SupportedIntent", intent);
        }
        w.close("scan:SupportedIntents");
    }

    /// `writeSettingProfile` — one profile per input source, numbered in the
    /// order the sources are written out.
    fn write_setting_profile(&self, w: &mut Writer, bits: u32) {
        w.open_attr("scan:SettingProfile", "name", "0");
        w.open("scan:ColorModes");
        for space in &self.txt_color_spaces {
            let mut depth = 8u32;
            while depth <= bits {
                w.raw("scan:ColorMode", &color_mode_name(space, depth));
                depth += 8;
            }
        }
        w.close("scan:ColorModes");
        w.open("scan:ColorSpaces");
        w.raw("scan:ColorSpace", "RGB");
        w.close("scan:ColorSpaces");
        w.open("scan:SupportedResolutions");
        if self.discrete.is_empty() {
            w.empty("scan:ResolutionRange");
            self.write_resolution_range(w, "scan:XResolutionRange");
            self.write_resolution_range(w, "scan:YResolutionRange");
        } else {
            w.open("scan:DiscreteResolutions");
            for res in &self.discrete {
                w.open("scan:DiscreteResolution");
                w.raw("scan:XResolution", &num(*res));
                w.raw("scan:YResolution", &num(*res));
                w.close("scan:DiscreteResolution");
            }
            w.close("scan:DiscreteResolutions");
        }
        w.close("scan:SupportedResolutions");
        w.open("scan:DocumentFormats");
        for format in &self.formats {
            w.raw("pwg:DocumentFormat", format);
        }
        w.close("scan:DocumentFormats");
        w.close("scan:SettingProfile");
    }

    fn write_resolution_range(&self, w: &mut Writer, tag: &str) {
        w.open(tag);
        w.raw("scan:Min", &num(self.res_min));
        w.raw("scan:Max", &num(self.res_max));
        w.raw("scan:Step", &num(self.res_step));
        w.close(tag);
    }
}

fn root_tag(name: &str) -> String {
    format!("{name} xmlns:pwg='{NS_PWG}' xmlns:scan='{NS_SCAN}'")
}

/// `colorMode()`: a grayscale space names its bits, a colour space triples them.
pub fn color_mode_name(space: &str, bits: u32) -> String {
    match space {
        "grayscale" => format!("Grayscale{bits}"),
        _ => format!("RGB{}", bits * 3),
    }
}

/// The prefix before the first colon, then make/model, then a counter that
/// keeps two identical devices apart.
fn stable_unique_name(name: &str, make_and_model: &str, instance: u32) -> String {
    let prefix = match name.find(':') {
        Some(pos) => name[..=pos].to_string(),
        None => format!("{name}:"),
    };
    format!("{prefix}{make_and_model}:{instance}")
}

/// The model as the product, without the USB address some backends append to it.
///
/// epsonscan2 reports `L3210 Series:003:005`, and the second triple is the number the
/// kernel happened to hand the printer when it was enumerated. Upstream copies that
/// string into `mMakeAndModel` (`scanner.cpp:486`) and then into the stable name and
/// the UUID, so `generateStableUniqueName`'s comment — "stable with regard to USB
/// renumbering" (`scanner.cpp:459`) — is defeated by the backend: power-cycling the
/// printer changes the UUID the client keyed its saved scanner on, and the entry has to
/// be added again. That is a large part of what "经常掉线" means here.
///
/// Dropping the pair is what makes the comment true. Two devices that then share a
/// name stay distinguishable: the instance counter still separates their UUIDs, and
/// `Server::announce` suffixes the second service, as upstream does.
fn product_name(model: &str) -> &str {
    let Some(device) = model.rfind(':') else {
        return model;
    };
    if !is_address_number(&model[device + 1..]) {
        return model;
    }
    let Some(bus) = model[..device].rfind(':') else {
        return model;
    };
    if !is_address_number(&model[bus + 1..device]) || bus == 0 {
        return model;
    }
    &model[..bus]
}

/// A `bus` or `device` number: short and all digits, which is why `Model 900:2400`
/// keeps its second number.
fn is_address_number(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4 && text.bytes().all(|b| b.is_ascii_digit())
}

/// `discretizeResolutions`: the minimum, then the doublings from 75 that land on
/// a step, then the maximum if it is not already there. The list is never empty,
/// which is why the range form below is all but unreachable.
fn discretize(min: f64, max: f64, step: f64) -> Vec<f64> {
    let step = if step < 1.0 { 1.0 } else { step };
    let mut resolutions = vec![min];
    let mut r = 75.0f64;
    let mut r2 = round_to_nearest_step(r, min, step);
    while r2 <= max {
        if r2 > *resolutions.last().unwrap() {
            resolutions.push(r2);
        }
        r *= 2.0;
        r2 = round_to_nearest_step(r, min, step);
    }
    let r2 = round_to_nearest_step(max, min, step);
    if r2 > *resolutions.last().unwrap() {
        resolutions.push(r2);
    }
    resolutions
}

/// Snapped down, not to the nearest: `min + floor((value - min) / step) * step`.
fn round_to_nearest_step(value: f64, min: f64, step: f64) -> f64 {
    if step <= 0.0 {
        return value;
    }
    min + ((value - min) / step).floor() * step
}

fn find_gray_name(modes: &[String]) -> Option<String> {
    ["True Gray", "Gray"]
        .iter()
        .find_map(|want| modes.iter().find(|m| m == want))
        .cloned()
        .or_else(|| modes.iter().find(|m| m.contains("Gray")).cloned())
}

fn find_color_name(modes: &[String]) -> Option<String> {
    modes
        .iter()
        .find(|m| *m == "Color")
        .cloned()
        .or_else(|| modes.iter().find(|m| m.contains("Color")).cloned())
}

fn find_flatbed_name(sources: &[String]) -> Option<String> {
    ["Platen", "FlatBed", "Flatbed", "Auto", "Normal"]
        .iter()
        .find_map(|want| sources.iter().find(|s| s == want))
        .cloned()
        .or_else(|| {
            sources
                .iter()
                .find(|s| s.contains("Flatbed") || s.contains("FlatBed") || s.contains("Platen"))
                .cloned()
        })
}

fn find_adf_simplex_name(sources: &[String]) -> Option<String> {
    ["Automatic Document Feeder", "ADF Simplex", "ADF Front", "ADF"]
        .iter()
        .find_map(|want| sources.iter().find(|s| s == want))
        .cloned()
        .or_else(|| sources.iter().find(|s| s.contains("ADF")).cloned())
}

fn find_adf_duplex_name(sources: &[String]) -> Option<String> {
    sources
        .iter()
        .find(|s| s.contains("Duplex"))
        .cloned()
        .or_else(|| sources.iter().find(|s| s.contains("duplex")).cloned())
}

/// Upstream keeps these as doubles and lets `ostream` decide: whole numbers
/// print without a fraction, the rest to six significant digits.
fn num(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn trim_slash(path: &str) -> String {
    match path {
        "" | "/" => String::new(),
        p => p.trim_end_matches('/').to_string(),
    }
}

/// Shared device descriptions for the tests in this crate. `l3210` is the
/// subset of the real model M1 dumped from the box.
#[cfg(test)]
pub mod fixture {
    use super::*;
    use airsane_sane::{Kind, OptionDescriptor, Unit, Value};

    pub fn option(name: &str, kind: Kind, unit: Unit, constraint: Constraint) -> OptionDescriptor {
        OptionDescriptor {
            index: 1,
            name: name.into(),
            title: name.into(),
            desc: String::new(),
            kind,
            unit,
            size: 4,
            cap: 0,
            constraint,
        }
    }

    pub fn range(min: f64, max: f64, quant: f64) -> Constraint {
        Constraint::Range {
            min: Value::Int(min as i32),
            max: Value::Int(max as i32),
            quant: Some(Value::Int(quant as i32)),
        }
    }

    pub fn mm_range(min: f64, max: f64) -> Constraint {
        Constraint::Range {
            min: Value::Fixed(min),
            max: Value::Fixed(max),
            quant: None,
        }
    }

    pub fn model(name: &str, options: Vec<OptionDescriptor>) -> Model {
        Model {
            info: DeviceInfo {
                name: name.into(),
                vendor: "EPSON".into(),
                model: "L3210 Series".into(),
                stype: "flatbed scanner".into(),
            },
            options,
            values: Vec::new(),
        }
    }

    pub fn l3210() -> Model {
        let mut model = model(
            "epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488",
            vec![
                option("resolution", Kind::Int, Unit::Dpi, range(50.0, 1200.0, 1.0)),
                option(
                    "mode",
                    Kind::Str,
                    Unit::None,
                    Constraint::Strings(vec![
                        "Color".into(),
                        "Grayscale".into(),
                        "Monochrome".into(),
                    ]),
                ),
                option(
                    "source",
                    Kind::Str,
                    Unit::None,
                    Constraint::Strings(vec!["Flatbed".into()]),
                ),
                option("tl-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 215.9)),
                option("tl-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 297.18)),
                option("br-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 215.9)),
                option("br-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 297.18)),
            ],
        );
        // The real backend writes the USB address into the model string beside the
        // product, which is the input the identity is built from.
        model.info.model = "L3210 Series:003:002".into();
        model
    }

    /// The smallest device the daemon accepts: a resolution and one mode.
    pub fn stub() -> Model {
        model(
            "stub:flat",
            vec![
                option("resolution", Kind::Int, Unit::Dpi, range(75.0, 600.0, 25.0)),
                option(
                    "mode",
                    Kind::Str,
                    Unit::None,
                    Constraint::Strings(vec!["Gray".into(), "Color".into()]),
                ),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;
    use airsane_sane::{Kind, Unit};

    fn scanner(model: Model) -> Scanner {
        Scanner::new(model, "/eSCL", 1).unwrap()
    }

    #[test]
    fn make_and_model_and_stable_name_follow_upstream() {
        let s = scanner(l3210());
        // The address epsonscan2 puts in the model string is not part of the product.
        assert_eq!(s.make_and_model(), "EPSON L3210 Series");
        // The prefix up to and including the first colon, not the whole device
        // name — that is what survives a USB renumbering.
        assert_eq!(
            s.stable_name(),
            "epsonscan2:EPSON L3210 Series:1"
        );
        assert_eq!(s.uuid().len(), 36);
        assert_eq!(&s.uuid()[14..15], "5");
    }

    /// The reason this daemon is allowed to depart from upstream's UUID here.
    ///
    /// Power-cycling the printer moves `bus:device`, and upstream derives the identity
    /// from a string that contains it, so every client's saved entry stops matching and
    /// the scanner has to be added again — which is the "掉线" the user reports. Here the
    /// two enumerations collapse to one identity, and a second device of the same model
    /// is still a second device.
    #[test]
    fn a_replug_does_not_rename_the_scanner() {
        let at = |address: &str| {
            let mut model = l3210();
            model.info.model = format!("L3210 Series:{address}");
            model.info.name = format!("epsonscan2:L3210 Series:{address}:esci2:usb:ES022A:4488");
            Scanner::new(model, "/eSCL", 1).unwrap()
        };
        let before = at("003:005");
        let after = at("003:002");
        assert_eq!(before.uuid(), after.uuid(), "the scanner changed identity");
        assert_eq!(before.stable_name(), after.stable_name());

        // Two of them at once: same product name, different devices.
        let twin = Scanner::new(l3210(), "/eSCL", 2).unwrap();
        assert_eq!(twin.make_and_model(), before.make_and_model());
        assert_ne!(twin.stable_name(), before.stable_name());
        assert_ne!(twin.uuid(), before.uuid());
    }

    #[test]
    fn an_address_is_only_stripped_when_it_is_one() {
        assert_eq!(product_name("L3210 Series:003:005"), "L3210 Series");
        assert_eq!(product_name("CanoScan 900F"), "CanoScan 900F");
        assert_eq!(product_name("Perfectia 1200:2400"), "Perfectia 1200:2400");
        assert_eq!(product_name("NetScanner:v2"), "NetScanner:v2");
        // A model that is nothing but an address keeps it; there is no product left.
        assert_eq!(product_name("003:005"), "003:005");
    }

    #[test]
    fn a_device_without_resolution_is_refused() {
        let err = Scanner::new(model("stub:x", vec![]), "/eSCL", 1).unwrap_err();
        assert!(err.contains("resolution"), "{err}");
    }

    /// The fallback a request that names no resolution gets is one the device can do: a
    /// scanner that cannot go below 350 dpi is asked for 350, not for the 300 that would
    /// otherwise be the answer — a default the backend refuses is a silent substitution.
    #[test]
    fn the_default_resolution_is_the_offered_one_nearest_300() {
        assert_eq!(scanner(l3210()).default_resolution(), 300.0);
        let coarse = scanner(model(
            "stub:coarse",
            vec![option("resolution", Kind::Int, Unit::Dpi, range(350.0, 1200.0, 50.0))],
        ));
        assert_eq!(coarse.form_resolutions(), vec![350.0, 600.0, 1200.0]);
        assert_eq!(coarse.default_resolution(), 350.0);
    }

    #[test]
    fn millimetres_become_pixels_at_three_hundred_dpi() {
        let s = scanner(l3210());
        let caps = s.capabilities_xml();
        // 215.9 mm * 300/25.4 = 2549.99… and 297.18 mm * 300/25.4 = 3509.99…,
        // each floored after adding a half, so 2550 and 3510.
        assert!(caps.contains("<scan:MaxWidth>2550</scan:MaxWidth>"), "{caps}");
        assert!(caps.contains("<scan:MaxHeight>3510</scan:MaxHeight>"), "{caps}");
        assert!(caps.contains("<scan:MaxPhysicalWidth>2550</scan:MaxPhysicalWidth>"), "{caps}");
        assert!(caps.contains("<scan:MaxOpticalXResolution>1200</scan:MaxOpticalXResolution>"), "{caps}");
    }

    #[test]
    fn a_missing_scan_area_falls_back_to_a4() {
        let mut options = vec![
            option("resolution", Kind::Int, Unit::Dpi, range(75.0, 600.0, 25.0)),
            option("mode", Kind::Str, Unit::None, Constraint::Strings(vec!["Gray".into(), "Color".into()])),
        ];
        options.push(option("bit-depth", Kind::Int, Unit::Bit, range(1.0, 8.0, 1.0)));
        let s = scanner(model("stub:flat", options));
        let caps = s.capabilities_xml();
        assert!(caps.contains("<scan:MaxWidth>2551</scan:MaxWidth>"), "{caps}");
        assert!(caps.contains("<scan:MaxHeight>3508</scan:MaxHeight>"), "{caps}");
    }

    #[test]
    fn color_modes_come_from_the_modes_a_backend_allows() {
        let s = scanner(l3210());
        assert_eq!(s.color_modes(), ["Grayscale8", "RGB24"]);
        assert_eq!(s.txt_color_spaces(), ["grayscale", "color"]);
        let caps = s.capabilities_xml();
        assert!(caps.contains("<scan:ColorMode>Grayscale8</scan:ColorMode>"), "{caps}");
        assert!(caps.contains("<scan:ColorMode>RGB24</scan:ColorMode>"), "{caps}");
    }

    #[test]
    fn a_device_with_only_adf_names_gets_no_platen() {
        let options = vec![
            option("resolution", Kind::Int, Unit::Dpi, range(75.0, 600.0, 75.0)),
            option("mode", Kind::Str, Unit::None, Constraint::Strings(vec!["Gray".into()])),
            option(
                "source",
                Kind::Str,
                Unit::None,
                Constraint::Strings(vec!["ADF".into(), "Duplex".into()]),
            ),
        ];
        let s = scanner(model("stub:adf", options));
        let caps = s.capabilities_xml();
        assert!(caps.contains("<scan:Adf>"), "{caps}");
        assert!(caps.contains("<scan:AdfOption>Duplex</scan:AdfOption>"), "{caps}");
        assert!(!caps.contains("<scan:Platen>"), "{caps}");
    }

    #[test]
    fn a_range_only_backend_still_gets_a_discrete_list() {
        // Upstream always fills the list — "mopria client assumes discrete
        // resolutions" — so the range form is what a backend with an explicit
        // numeric list produces instead.
        let s = scanner(l3210());
        let caps = s.capabilities_xml();
        assert!(caps.contains("<scan:DiscreteResolutions>"), "{caps}");
        assert!(caps.contains("<scan:XResolution>75</scan:XResolution>"), "{caps}");
        assert!(!caps.contains("<scan:ResolutionRange />"), "{caps}");
    }

    #[test]
    fn discretize_starts_at_the_minimum_and_doubles_from_seventy_five() {
        assert_eq!(
            discretize(60.0, 1200.0, 1.0),
            vec![60.0, 75.0, 150.0, 300.0, 600.0, 1200.0]
        );
        // 75 snaps down to 50, which the minimum already covers, so it is not
        // repeated; the doublings that survive are the ones above the last entry.
        assert_eq!(discretize(50.0, 300.0, 50.0), vec![50.0, 150.0, 300.0]);
        assert_eq!(discretize(300.0, 600.0, 100.0), vec![300.0, 600.0]);
    }

    #[test]
    fn capability_document_layout_matches_the_spec_upstream_targets() {
        let caps = scanner(l3210()).capabilities_xml();
        assert!(caps.starts_with("<?xml version='1.0' encoding='UTF-8'?>\r\n<scan:ScannerCapabilities xmlns:pwg="));
        assert!(caps.ends_with("</scan:ScannerCapabilities>\r\n"));
        assert!(caps.contains("<pwg:MakeAndModel>EPSON L3210 Series</pwg:MakeAndModel>"));
        assert!(caps.contains("<pwg:DocumentFormat>application/pdf</pwg:DocumentFormat>"));
        assert!(caps.contains("<scan:MaxScanRegions>1</scan:MaxScanRegions>"));
        assert!(caps.contains("<scan:SupportedIntent>Preview</scan:SupportedIntent>"));
    }

    #[test]
    fn status_reports_idle_when_nothing_is_scanning() {
        let status = scanner(l3210()).status_xml("Idle", &[]);
        assert!(status.contains("<pwg:State>Idle</pwg:State>"), "{status}");
        assert!(status.contains("<scan:Jobs>\r\n</scan:Jobs>"), "{status}");
    }

    /// The block `ScanJob::writeJobInfoXml` emits, tag for tag: a client waiting
    /// on a page polls this document and reads progress out of it.
    #[test]
    fn a_live_job_is_listed_with_its_state_and_reason() {
        let job = crate::scan::JobInfo {
            uri: "/eSCL/eSCL/ScanJobs/6f1c".into(),
            uuid: "6f1c".into(),
            age: 4,
            state: "Processing",
            images: 0,
            reason: "JobScanning",
        };
        let status = scanner(l3210()).status_xml("Processing", &[job]);
        assert!(status.contains("<pwg:State>Processing</pwg:State>"), "{status}");
        assert!(status.contains("<scan:JobInfo>\r\n"), "{status}");
        assert!(status.contains("<pwg:JobUri>/eSCL/eSCL/ScanJobs/6f1c</pwg:JobUri>"));
        assert!(status.contains("<scan:Age>4</scan:Age>"));
        assert!(status.contains("<pwg:JobState>Processing</pwg:JobState>"));
        assert!(status.contains("<pwg:ImagesCompleted>0</pwg:ImagesCompleted>"));
        assert!(status.contains("<pwg:JobStateReason>JobScanning</pwg:JobStateReason>"));
        assert!(status.ends_with("</scan:ScannerStatus>\r\n"));
    }

    #[test]
    fn the_first_scanner_answers_at_the_compatible_path() {
        let mut s = scanner(l3210());
        s.set_uri(0);
        assert_eq!(s.uri(), "/eSCL");
        assert_eq!(s.path(), "/eSCL/eSCL");
        s.set_uri(1);
        assert!(s.uri().starts_with('/'));
        assert_eq!(s.uri().len(), 37);
    }

    /// The record the C++ daemon answers with on the box, taken from
    /// `avahi-browse -rt _uscan._tcp` there (`:8090`, hostname `printer`). These
    /// keys are all a client sees before it has asked anything, so the set and the
    /// spellings are the contract: `pdl` is MIME types comma-joined, `is` names the
    /// sources in lowercase, `duplex` is `T`/`F` and never absent, `rs` is a path
    /// with no leading slash.
    ///
    /// The one entry that is not in the capture is `image/tiff` in `pdl`: the list is
    /// what this daemon can encode, and it grew by the format when the encoder did (#55).
    /// A client reads `pdl` as an offer, so a format advertised here has to be deliverable.
    ///
    /// `ty` and `uuid` are checked apart because both belong to the device rather
    /// than to the record: the live `ty` carries the USB address epsonscan2 puts in
    /// its model string, and the UUID folds in `/etc/machine-id`, which a test on
    /// another machine cannot claim to know. `uuid.rs` pins both against the box.
    #[test]
    fn the_announcement_is_the_record_the_live_daemon_broadcasts() {
        let mut s = scanner(l3210());
        s.set_uri(0);
        s.set_admin_url("http://printer:8090/eSCL");
        s.set_icon_url("http://printer:8090/eSCL/ScannerIcon");
        let service = s.mdns_service(8090, "printer", false);

        assert_eq!(service.instance, "EPSON L3210 Series");
        assert_eq!(service.service_type(), "_uscan._tcp");
        assert_eq!(service.port, 8090);
        let keys: Vec<&str> = service.txt.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "adminurl",
                "cs",
                "duplex",
                "is",
                "note",
                "pdl",
                "representation",
                "rs",
                "txtvers",
                "ty",
                "uuid",
                "vers"
            ]
        );
        for (key, want) in [
            ("txtvers", "1"),
            ("vers", "2.0"),
            ("pdl", "application/pdf,image/jpeg,image/png,image/tiff"),
            ("note", "printer"),
            ("rs", "eSCL"),
            ("cs", "grayscale,color"),
            ("is", "platen"),
            ("duplex", "F"),
            ("adminurl", "http://printer:8090/eSCL"),
            ("representation", "http://printer:8090/eSCL/ScannerIcon"),
        ] {
            assert_eq!(service.txt[key], want, "{key}");
        }
        assert_eq!(&service.txt["ty"], "EPSON L3210 Series");
        assert_eq!(service.txt["uuid"].len(), 36);
        assert_eq!(&service.txt["uuid"][14..15], "5");
    }

    /// A device with no admin page and no icon is what `--web-interface=false`
    /// and `--icon=` announce: upstream leaves the two URL keys out rather than
    /// writing an empty one, and a client that reads `adminurl=` as far as an
    /// empty string is worse off than one that does not offer the settings page.
    #[test]
    fn the_url_keys_are_absent_rather_than_empty() {
        let mut s = scanner(l3210());
        s.set_uri(0);
        let service = s.mdns_service(8091, "box", false);
        assert!(!service.txt.contains_key("adminurl"));
        assert!(!service.txt.contains_key("representation"));
        assert_eq!(service.port, 8091);
    }

    /// A second scanner moves under its own UUID, and the announcement follows:
    /// `rs` is what a client joins to the host, so the two must not disagree.
    #[test]
    fn a_second_scanner_is_announced_under_its_own_uuid() {
        let mut s = scanner(l3210());
        s.set_uri(1);
        let service = s.mdns_service(8091, "box", false);
        assert_eq!(service.txt["rs"], s.uuid());
        assert!(!service.txt["rs"].contains('/'));
    }

    #[test]
    fn the_secure_variant_is_the_one_nobody_on_this_lan_uses() {
        let s = scanner(l3210());
        assert_eq!(s.mdns_service(8091, "box", true).service_type(), "_uscans._tcp");
    }
}
