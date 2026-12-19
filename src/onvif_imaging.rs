//! ONVIF imaging settings (brightness, contrast, saturation, sharpness, the
//! IR cut filter) for cameras without Reolink's web API: the Reolink
//! doorbell and the Tapo C121. Only settings the camera reports both a
//! value and a range for are offered.

use anyhow::{Context, Result};
use roxmltree::Node;

use crate::camera::Credentials;
use crate::onvif::{child, descendant, text_at, xml_escape, Client};

const GET_ALL_CAPABILITIES: &str =
    "<tds:GetCapabilities><tds:Category>All</tds:Category></tds:GetCapabilities>";
const GET_VIDEO_SOURCES: &str = "<trt:GetVideoSources/>";

/// The level settings Lookout offers: (ONVIF element, label), in the
/// order of ImagingSettings20 (the order SetImagingSettings must use).
const LEVELS: [(&str, &str); 4] = [
    ("Brightness", "Brightness"),
    ("ColorSaturation", "Saturation"),
    ("Contrast", "Contrast"),
    ("Sharpness", "Sharpness"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Imaging {
    /// In schema order.
    pub levels: Vec<Level>,
    pub ir_cut: Option<IrCut>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Level {
    pub element: &'static str,
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
    pub value: f64,
}

/// Day/night: the IR cut filter is ON in daylight (colour) and OFF at
/// night (black and white, with infrared light).
#[derive(Debug, Clone, PartialEq)]
pub struct IrCut {
    /// What the camera allows: some of ON, OFF, AUTO.
    pub modes: Vec<String>,
    pub mode: String,
}

impl IrCut {
    pub fn label(mode: &str) -> String {
        match mode {
            "AUTO" => "Auto".into(),
            "ON" => "Day (colour)".into(),
            "OFF" => "Night (black and white)".into(),
            other => other.to_string(),
        }
    }
}

/// The imaging service and the video source to ask it about.
pub struct Target {
    client: Client,
    imaging_url: String,
    source: String,
}

impl Target {
    pub fn connect(device_url: &str, credentials: &Credentials) -> Result<Self> {
        let mut client = Client::new(credentials.clone());
        client.sync_clock(device_url);
        let caps = client.call(device_url, GET_ALL_CAPABILITIES, true)?;
        let doc = roxmltree::Document::parse(&caps).context("the camera sent invalid XML")?;
        let xaddr = |service: &str| {
            descendant(doc.root(), service).and_then(|n| text_at(n, &["XAddr"])).filter(|x| !x.is_empty())
        };
        let imaging_url = xaddr("Imaging").context("the camera has no ONVIF imaging service")?;
        let media_url = xaddr("Media").unwrap_or_else(|| device_url.to_string());
        let sources = client.call(&media_url, GET_VIDEO_SOURCES, true)?;
        let source = parse_video_source(&sources).context("the camera reported no video source")?;
        Ok(Self { client, imaging_url, source })
    }

    pub fn read(&self) -> Result<Imaging> {
        let token = xml_escape(&self.source);
        let settings = self.client.call(
            &self.imaging_url,
            &format!("<timg:GetImagingSettings><timg:VideoSourceToken>{token}</timg:VideoSourceToken></timg:GetImagingSettings>"),
            true,
        )?;
        let options = self.client.call(
            &self.imaging_url,
            &format!(
                "<timg:GetOptions><timg:VideoSourceToken>{token}</timg:VideoSourceToken></timg:GetOptions>"
            ),
            true,
        )?;
        parse(&settings, &options)
    }

    pub fn write(&self, imaging: &Imaging) -> Result<()> {
        self.client.call(&self.imaging_url, &set_body(&self.source, imaging), true).map(|_| ())
    }
}

fn parse_video_source(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    doc.descendants()
        .find(|n| n.tag_name().name() == "VideoSources")
        .and_then(|n| n.attribute("token"))
        .map(String::from)
}

fn parse(settings_xml: &str, options_xml: &str) -> Result<Imaging> {
    let settings_doc = roxmltree::Document::parse(settings_xml).context("the camera sent invalid XML")?;
    let options_doc = roxmltree::Document::parse(options_xml).context("the camera sent invalid XML")?;
    let settings =
        descendant(settings_doc.root(), "ImagingSettings").context("no imaging settings in the reply")?;
    let options =
        descendant(options_doc.root(), "ImagingOptions").context("no imaging options in the reply")?;

    let number = |node: Node, path: &[&str]| text_at(node, path).and_then(|t| t.parse::<f64>().ok());
    let levels = LEVELS
        .iter()
        .filter_map(|&(element, label)| {
            let value = number(settings, &[element])?;
            let range = child(options, element)?;
            let (min, max) = (number(range, &["Min"])?, number(range, &["Max"])?);
            (min < max).then_some(Level { element, label, min, max, value })
        })
        .collect();

    let modes: Vec<String> = options
        .children()
        .filter(|n| n.tag_name().name() == "IrCutFilterModes")
        .filter_map(|n| n.text().map(|t| t.trim().to_string()))
        .collect();
    let ir_cut =
        text_at(settings, &["IrCutFilter"]).filter(|_| modes.len() > 1).map(|mode| IrCut { modes, mode });
    Ok(Imaging { levels, ir_cut })
}

/// SetImagingSettings with the offered settings only (others are left as
/// they are), kept after a reboot.
fn set_body(source: &str, imaging: &Imaging) -> String {
    let level = |element: &str| {
        imaging
            .levels
            .iter()
            .find(|l| l.element == element)
            .map(|l| format!("<tt:{element}>{}</tt:{element}>", l.value.round()))
            .unwrap_or_default()
    };
    // Schema order: Brightness, ColorSaturation, Contrast, IrCutFilter, Sharpness.
    let ir_cut = imaging
        .ir_cut
        .as_ref()
        .map(|c| format!("<tt:IrCutFilter>{}</tt:IrCutFilter>", xml_escape(&c.mode)))
        .unwrap_or_default();
    format!(
        "<timg:SetImagingSettings><timg:VideoSourceToken>{}</timg:VideoSourceToken><timg:ImagingSettings>\
         {}{}{}{ir_cut}{}</timg:ImagingSettings><timg:ForcePersistence>true</timg:ForcePersistence>\
         </timg:SetImagingSettings>",
        xml_escape(source),
        level("Brightness"),
        level("ColorSaturation"),
        level("Contrast"),
        level("Sharpness"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // The doorbell's replies (namespaces as the camera sends them, trimmed).
    const DOORBELL_SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?><SOAP-ENV:Envelope xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl"><SOAP-ENV:Body><timg:GetImagingSettingsResponse><timg:ImagingSettings><tt:Brightness>128</tt:Brightness><tt:ColorSaturation>128</tt:ColorSaturation><tt:Contrast>128</tt:Contrast><tt:IrCutFilter>AUTO</tt:IrCutFilter><tt:Sharpness>128</tt:Sharpness></timg:ImagingSettings></timg:GetImagingSettingsResponse></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;
    const DOORBELL_OPTIONS: &str = r#"<?xml version="1.0" encoding="UTF-8"?><SOAP-ENV:Envelope xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl"><SOAP-ENV:Body><timg:GetOptionsResponse><timg:ImagingOptions><tt:Brightness><tt:Min>0</tt:Min><tt:Max>255</tt:Max></tt:Brightness><tt:ColorSaturation><tt:Min>0</tt:Min><tt:Max>255</tt:Max></tt:ColorSaturation><tt:Contrast><tt:Min>0</tt:Min><tt:Max>255</tt:Max></tt:Contrast><tt:IrCutFilterModes>AUTO</tt:IrCutFilterModes><tt:IrCutFilterModes>OFF</tt:IrCutFilterModes><tt:Sharpness><tt:Min>0</tt:Min><tt:Max>255</tt:Max></tt:Sharpness></timg:ImagingOptions></timg:GetOptionsResponse></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;
    // The Tapo C121's: 0–100 and no IR cut filter.
    const TAPO_SETTINGS: &str = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl"><s:Body><timg:GetImagingSettingsResponse><timg:ImagingSettings><tt:Brightness>50</tt:Brightness><tt:ColorSaturation>50</tt:ColorSaturation><tt:Contrast>50</tt:Contrast><tt:Sharpness>50</tt:Sharpness></timg:ImagingSettings></timg:GetImagingSettingsResponse></s:Body></s:Envelope>"#;
    const TAPO_OPTIONS: &str = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl"><s:Body><timg:GetOptionsResponse><timg:ImagingOptions><tt:Brightness><tt:Min>0</tt:Min><tt:Max>100</tt:Max></tt:Brightness><tt:ColorSaturation><tt:Min>0</tt:Min><tt:Max>100</tt:Max></tt:ColorSaturation><tt:Contrast><tt:Min>0</tt:Min><tt:Max>100</tt:Max></tt:Contrast><tt:Sharpness><tt:Min>0</tt:Min><tt:Max>100</tt:Max></tt:Sharpness></timg:ImagingOptions></timg:GetOptionsResponse></s:Body></s:Envelope>"#;

    #[test]
    fn parses_doorbell() {
        let imaging = parse(DOORBELL_SETTINGS, DOORBELL_OPTIONS).unwrap();
        let names: Vec<_> = imaging.levels.iter().map(|l| l.element).collect();
        assert_eq!(names, ["Brightness", "ColorSaturation", "Contrast", "Sharpness"]);
        assert_eq!(
            (imaging.levels[0].min, imaging.levels[0].max, imaging.levels[0].value),
            (0.0, 255.0, 128.0)
        );
        let ir = imaging.ir_cut.unwrap();
        assert_eq!(ir.mode, "AUTO");
        assert_eq!(ir.modes, ["AUTO", "OFF"]);
    }

    #[test]
    fn parses_tapo_without_ir_cut() {
        let imaging = parse(TAPO_SETTINGS, TAPO_OPTIONS).unwrap();
        assert_eq!(imaging.levels.len(), 4);
        assert_eq!(imaging.levels[2].max, 100.0);
        assert_eq!(imaging.ir_cut, None);
    }

    #[test]
    fn set_body_is_in_schema_order() {
        let mut imaging = parse(DOORBELL_SETTINGS, DOORBELL_OPTIONS).unwrap();
        imaging.levels[0].value = 140.4;
        imaging.ir_cut.as_mut().unwrap().mode = "OFF".into();
        let body = set_body("000", &imaging);
        assert!(body.contains("<timg:VideoSourceToken>000</timg:VideoSourceToken>"));
        assert!(body.contains(
            "<tt:Brightness>140</tt:Brightness><tt:ColorSaturation>128</tt:ColorSaturation>\
             <tt:Contrast>128</tt:Contrast><tt:IrCutFilter>OFF</tt:IrCutFilter><tt:Sharpness>128</tt:Sharpness>"
        ));
        assert!(body.contains("<timg:ForcePersistence>true</timg:ForcePersistence>"));
    }

    #[test]
    fn finds_video_source_token() {
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl"><s:Body><trt:GetVideoSourcesResponse><trt:VideoSources token="raw_vs1"/></trt:GetVideoSourcesResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_video_source(xml).as_deref(), Some("raw_vs1"));
    }
}
