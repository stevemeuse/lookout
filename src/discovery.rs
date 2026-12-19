//! Finding cameras on the local network (milestone 1).
//!
//! Plan: send an ONVIF WS-Discovery Probe (SOAP over UDP multicast to
//! 239.255.255.250:3702) and collect the ProbeMatch replies, which carry
//! each device's XAddrs (its ONVIF device service URLs).
