//! Distances within one frame (algorithms A.6).

use super::js;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

/// The geometry of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameKind {
    Plane,
    Sphere,
    Graph,
}

/// Which surface of a sphere distances run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    #[default]
    Outer,
    Inner,
}

fn default_true() -> bool {
    true
}

/// A frame's metric keys (spec 6.1).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Frame {
    pub frame_kind: FrameKind,
    #[serde(default)]
    pub x_min: Option<f64>,
    #[serde(default)]
    pub x_max: Option<f64>,
    #[serde(default)]
    pub y_min: Option<f64>,
    #[serde(default)]
    pub y_max: Option<f64>,
    #[serde(default)]
    pub wrap_x: bool,
    #[serde(default)]
    pub wrap_y: bool,
    #[serde(default)]
    pub radius: Option<f64>,
    #[serde(default)]
    pub surface: Surface,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default = "default_true")]
    pub to_scale: bool,
    /// The world the frame belongs to, a reference (A.7: default frames).
    #[serde(default)]
    pub world: Option<String>,
    /// The frame's own timeline, a reference (spec 5.2 step 2).
    #[serde(default)]
    pub timeline: Option<String>,
}

/// A position in a frame: `x`/`y` on a plane, `lat`/`lon` on a sphere.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, Serialize)]
pub struct Point {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
}

/// A distance answer (spec 7.2).
#[derive(Debug, Clone, PartialEq)]
pub enum DistanceAnswer {
    Value {
        distance: f64,
        unit: Option<String>,
        /// The frame is not to scale.
        indicative: bool,
    },
    NotApplicable {
        reason: String,
    },
}

impl Serialize for DistanceAnswer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Value<'a> {
            distance: f64,
            unit: Option<&'a str>,
        }
        impl Serialize for Value<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("distance", &Number(self.distance))?;
                map.serialize_entry("unit", &self.unit)?;
                map.end()
            }
        }
        struct Number(f64);
        impl Serialize for Number {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                js::serialize_number(self.0, serializer)
            }
        }
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Value {
                distance,
                unit,
                indicative,
            } => {
                map.serialize_entry("status", "value")?;
                map.serialize_entry(
                    "value",
                    &Value {
                        distance: *distance,
                        unit: unit.as_deref(),
                    },
                )?;
                map.serialize_entry("approximate", &false)?;
                if *indicative {
                    map.serialize_entry("indicative", &true)?;
                }
            }
            Self::NotApplicable { reason } => {
                map.serialize_entry("status", "not_applicable")?;
                map.serialize_entry("reason", reason)?;
            }
        }
        map.end()
    }
}

impl Frame {
    /// `distance(frame, p, q)` (A.6). Missing coordinates read as 0.
    #[must_use]
    pub fn distance(&self, p: &Point, q: &Point) -> DistanceAnswer {
        let distance = match self.frame_kind {
            FrameKind::Graph => {
                return DistanceAnswer::NotApplicable {
                    reason: "graph frame: no metric".to_string(),
                }
            }
            FrameKind::Plane => {
                let axis = |a: Option<f64>,
                            b: Option<f64>,
                            wrap: bool,
                            min: Option<f64>,
                            max: Option<f64>| {
                    let d = (a.unwrap_or(0.0) - b.unwrap_or(0.0)).abs();
                    match (wrap, min, max) {
                        (true, Some(min), Some(max)) => {
                            let width = max - min;
                            d.min(width - d)
                        }
                        _ => d,
                    }
                };
                let dx = axis(p.x, q.x, self.wrap_x, self.x_min, self.x_max);
                let dy = axis(p.y, q.y, self.wrap_y, self.y_min, self.y_max);
                // Never `hypot`, which rounds differently (C13).
                (dx * dx + dy * dy).sqrt()
            }
            FrameKind::Sphere => {
                let radius = self.radius.unwrap_or(1.0);
                let rad =
                    |degrees: Option<f64>| (degrees.unwrap_or(0.0) * std::f64::consts::PI) / 180.0;
                let (phi1, phi2) = (rad(p.lat), rad(q.lat));
                let delta = rad(q.lon) - rad(p.lon);
                let a = phi2.cos() * delta.sin();
                let b = phi1.cos() * phi2.sin() - phi1.sin() * phi2.cos() * delta.cos();
                let sigma = (a * a + b * b)
                    .sqrt()
                    .atan2(phi1.sin() * phi2.sin() + phi1.cos() * phi2.cos() * delta.cos());
                match self.surface {
                    Surface::Outer => radius * sigma,
                    Surface::Inner => 2.0 * radius * (sigma / 2.0).sin(),
                }
            }
        };
        DistanceAnswer::Value {
            distance,
            unit: self.unit.clone(),
            indicative: !self.to_scale,
        }
    }
}
