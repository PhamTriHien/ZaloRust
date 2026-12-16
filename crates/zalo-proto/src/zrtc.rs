use crate::error::{Result, ZaloError};

/// Maximum UDP datagram size for ZRTC relay and peer-to-peer packets.
pub const MAX_UDP_DATAGRAM_LEN: usize = 1500;

/// Maximum media payload size inside a ZRTC relay packet.
pub const MAX_MEDIA_PAYLOAD_LEN: usize = 1400;

/// Fixed user ID sent in ZRTC RTT echo probe packets.
pub const ECHO_USER_ID: u32 = 0x003e_9765;

/// Fixed token sent in ZRTC RTT echo probe packets.
pub const ECHO_TOKEN: u32 = 0x012f_833c;

/// Minimum valid decoded UDP datagram length for ZRTC packets.
const MIN_UDP_PACKET_LEN: usize = 4;

/// Size in bytes of the fixed little-endian [`ZrtpHeader`].
pub const ZRTP_HEADER_LEN: usize = 21;

/// Maximum length of a ZRTC payload inside a TCP-framed packet (`1500 - 4`).
pub const MAX_TCP_PAYLOAD_LEN: usize = MAX_UDP_DATAGRAM_LEN - 4;

/// Wire message type bytes (`msgType`) for the binary `ZRTC` / `ZRTPPacket` protocol.
pub struct MsgType;

impl MsgType {
    /// Request or control packet (`0x01`).
    pub const REQUEST: u8 = 0x01;
    /// Response packet (`0x02`).
    pub const RESPONSE: u8 = 0x02;
    /// Client-to-relay audio RTP packet (`0x03`).
    pub const AUDIO_RTP_OUT: u8 = 0x03;
    /// Relay-to-client audio RTP packet (`0x04`).
    pub const AUDIO_RTP_IN: u8 = 0x04;
    /// Bidirectional audio RTCP packet (`0x05`).
    pub const AUDIO_RTCP: u8 = 0x05;
    /// Auxiliary / data packet (`0x07`).
    pub const AUX: u8 = 0x07;
    /// Client-to-relay video RTP packet (`0x0d`).
    pub const VIDEO_RTP_OUT: u8 = 0x0d;
    /// Relay-to-client video RTP packet (`0x0e`).
    pub const VIDEO_RTP_IN: u8 = 0x0e;
    /// Bidirectional video RTCP packet (`0x0f`).
    pub const VIDEO_RTCP: u8 = 0x0f;
    /// Peer-to-peer packet (`0x7f`).
    pub const P2P: u8 = 0x7f;
}

/// Outbound media stream kind for [`ZrtpPacket::RelayMediaOut`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayMediaOutKind {
    AudioRtp = MsgType::AUDIO_RTP_OUT,
    AudioRtcp = MsgType::AUDIO_RTCP,
    Aux = MsgType::AUX,
    VideoRtp = MsgType::VIDEO_RTP_OUT,
    VideoRtcp = MsgType::VIDEO_RTCP,
}

impl RelayMediaOutKind {
    /// Returns the wire `msg_type` byte for this outbound media kind.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// 21-byte little-endian header for ZRTC control packets (`0x01`, `0x02`, and `0x7f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZrtpHeader {
    pub msg_type: u8,
    pub version: u8,
    pub reserved0: u32,
    pub seq: u32,
    pub user_id: u32,
    pub token: u32,
    pub cmd: u16,
    pub sub_cmd: u8,
}

impl ZrtpHeader {
    /// Encodes the 21-byte header into `buf` in little-endian byte order.
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.push(self.msg_type);
        buf.push(self.version);
        buf.extend_from_slice(&self.reserved0.to_le_bytes());
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.extend_from_slice(&self.user_id.to_le_bytes());
        buf.extend_from_slice(&self.token.to_le_bytes());
        buf.extend_from_slice(&self.cmd.to_le_bytes());
        buf.push(self.sub_cmd);
    }

    /// Decodes a 21-byte header from `data`, returning the header and remaining body slice.
    pub fn decode(data: &[u8]) -> Result<(Self, &[u8])> {
        if data.len() < ZRTP_HEADER_LEN {
            return Err(ZaloError::InvalidArgument(format!(
                "ZRTP control header too short: expected >= {ZRTP_HEADER_LEN} bytes, got {}",
                data.len()
            )));
        }
        let header = Self {
            msg_type: data[0],
            version: data[1],
            reserved0: u32::from_le_bytes([data[2], data[3], data[4], data[5]]),
            seq: u32::from_le_bytes([data[6], data[7], data[8], data[9]]),
            user_id: u32::from_le_bytes([data[10], data[11], data[12], data[13]]),
            token: u32::from_le_bytes([data[14], data[15], data[16], data[17]]),
            cmd: u16::from_le_bytes([data[18], data[19]]),
            sub_cmd: data[20],
        };
        Ok((header, &data[ZRTP_HEADER_LEN..]))
    }
}

/// Decoded ZRTC control or media packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZrtpPacket {
    /// Session initialization request (`cmd = 11` caller / `12` callee; `sub_cmd = 1` 1:1 / `4` group).
    InitZrtpReq {
        is_caller: bool,
        is_group: bool,
        user_id: u32,
        call_id: u32,
        partner_id: i32,
        session_id: String,
        extra_data: Vec<u8>,
    },
    /// Session initialization response (`cmd = 11 | 12`, `msg_type = 0x02`).
    InitZrtpResp {
        cmd: u16,
        user_id: u32,
        res_code: i32,
        call_id: u32,
        token: u32,
        extra_data: Vec<u8>,
    },
    /// Echo RTT probe (`cmd = 5`, `sub_cmd = 0`).
    Echo {
        seq: u32,
        timestamp_ascii: String,
    },
    /// Relay keepalive ping (`cmd = 2`, `sub_cmd = 1`).
    RelayPing {
        user_id: u32,
        token: u32,
        session_id: String,
    },
    /// In-call control ping/pong (`cmd = 32`; `str32` for `sub_cmd` 7..=11, 16, 17; `str16` for 12, 13).
    InCallPingPong {
        seq: u32,
        user_id: u32,
        token: u32,
        sub_cmd: u8,
        body: Vec<u8>,
    },
    /// Relay address migration request (`cmd = 14`, `sub_cmd = 1`).
    ChangeAddressReq {
        user_id: u32,
        token: u32,
        session_id: String,
    },
    /// Fixed 25-byte call teardown request (`cmd = 3`).
    EndCallReq {
        version: u8,
        user_id: u32,
        token: u32,
        sub_cmd: u8,
        call_id: u32,
    },
    /// Status response for EndCall (`cmd = 3`) or ChangeAddress (`cmd = 14`).
    StatusResp {
        cmd: u16,
        token: u32,
        user_id: u32,
        res_code: i32,
    },
    /// Group SFU control response (`msg_type = 2`) or push (`msg_type = 1`) for `cmd = 33 | 51`.
    GroupControl {
        msg_type: u8,
        version: u8,
        seq: u32,
        user_id: u32,
        token: u32,
        cmd: u16,
        sub_cmd: u8,
        res_code: Option<i32>,
        session_id: Option<String>,
        param: Vec<u8>,
    },
    /// Outbound relay media packet with 5-byte header `[msg_type][u32_le token][payload]`.
    RelayMediaOut {
        media_type: RelayMediaOutKind,
        token: u32,
        payload: Vec<u8>,
    },
    /// Inbound relay RTP or Aux packet with 1-byte header `[msg_type][payload]`.
    RelayRtpIn {
        is_video: bool,
        is_aux: bool,
        payload: Vec<u8>,
    },
    /// Inbound relay RTCP packet with 5-byte header `[msg_type][u32_le token][payload]`.
    RelayRtcpIn {
        is_video: bool,
        token: u32,
        payload: Vec<u8>,
    },
    /// Fallback control packet preserving unhandled `0x01`, `0x02`, or `0x7f` packets intact.
    RawControl {
        header: ZrtpHeader,
        body: Vec<u8>,
    },
}

/// Writes a `u16_le`-prefixed byte slice (without NUL terminator).
pub fn write_str16(buf: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    let len = u16::try_from(data.len()).map_err(|_| {
        ZaloError::InvalidArgument(format!("str16 length exceeds u16::MAX: {}", data.len()))
    })?;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(data);
    Ok(())
}

/// Writes a `u32_le`-prefixed byte slice (without NUL terminator).
pub fn write_str32(buf: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).map_err(|_| {
        ZaloError::InvalidArgument(format!("str32 length exceeds u32::MAX: {}", data.len()))
    })?;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(data);
    Ok(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            ZaloError::InvalidArgument("ZRTP length overflow".into())
        })?;
        if end > self.buf.len() {
            return Err(ZaloError::InvalidArgument(format!(
                "ZRTP truncated read: needed {len} bytes at offset {}, remaining {}",
                self.pos,
                self.remaining()
            )));
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32_le(&mut self) -> Result<u32> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i32_le(&mut self) -> Result<i32> {
        let bytes = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_str16_bytes(&mut self) -> Result<&'a [u8]> {
        let len_bytes = self.read_bytes(2)?;
        let len = u16::from_le_bytes([len_bytes[0], len_bytes[1]]) as usize;
        self.read_bytes(len)
    }

    fn read_str16_string(&mut self) -> Result<String> {
        let raw = self.read_str16_bytes()?;
        std::str::from_utf8(raw)
            .map(str::to_string)
            .map_err(|e| ZaloError::InvalidArgument(format!("Invalid UTF-8 in ZRTP str16: {e}")))
    }

    fn read_str32_bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.read_u32_le()? as usize;
        self.read_bytes(len)
    }
}

impl ZrtpPacket {
    /// Returns `true` if this packet carries RTCP media feedback.
    pub fn is_rtcp(&self) -> bool {
        matches!(
            self,
            Self::RelayRtcpIn { .. }
                | Self::RelayMediaOut {
                    media_type: RelayMediaOutKind::AudioRtcp | RelayMediaOutKind::VideoRtcp,
                    ..
                }
        )
    }

    /// Returns `true` if this packet carries RTP media.
    pub fn is_rtp(&self) -> bool {
        matches!(
            self,
            Self::RelayRtpIn { is_aux: false, .. }
                | Self::RelayMediaOut {
                    media_type: RelayMediaOutKind::AudioRtp | RelayMediaOutKind::VideoRtp,
                    ..
                }
        )
    }

    /// Consumes a media packet and returns its inner RTP/RTCP/Aux payload.
    pub fn into_payload(self) -> Option<Vec<u8>> {
        match self {
            Self::RelayMediaOut { payload, .. }
            | Self::RelayRtpIn { payload, .. }
            | Self::RelayRtcpIn { payload, .. } => Some(payload),
            _ => None,
        }
    }

    /// Borrows the inner RTP/RTCP/Aux payload slice for media packets.
    pub fn payload(&self) -> Option<&[u8]> {
        match self {
            Self::RelayMediaOut { payload, .. }
            | Self::RelayRtpIn { payload, .. }
            | Self::RelayRtcpIn { payload, .. } => Some(payload.as_slice()),
            _ => None,
        }
    }

    /// Encodes the packet into its little-endian ZRTC wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(64);
        match self {
            Self::InitZrtpReq {
                is_caller,
                is_group,
                user_id,
                call_id,
                partner_id,
                session_id,
                extra_data,
            } => {
                if session_id.is_empty() {
                    return Err(ZaloError::InvalidArgument(
                        "InitZrtpReq session_id cannot be empty".into(),
                    ));
                }
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: 0x7e,
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: 0,
                    cmd: if *is_caller { 11 } else { 12 },
                    sub_cmd: if *is_group { 4 } else { 1 },
                }
                .encode(&mut out);
                let (wire_call_id, wire_partner_id) = if *is_group {
                    (0, 0)
                } else {
                    (*call_id, *partner_id)
                };
                out.extend_from_slice(&wire_call_id.to_le_bytes());
                out.extend_from_slice(&wire_partner_id.to_le_bytes());
                write_str16(&mut out, session_id.as_bytes())?;
                if *is_group || !extra_data.is_empty() {
                    write_str16(&mut out, extra_data)?;
                }
            }
            Self::InitZrtpResp {
                cmd,
                user_id,
                res_code,
                call_id,
                token,
                extra_data,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::RESPONSE,
                    version: 0x7e,
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: *token,
                    cmd: *cmd,
                    sub_cmd: 0,
                }
                .encode(&mut out);
                out.extend_from_slice(&res_code.to_le_bytes());
                if *res_code == 0 {
                    out.extend_from_slice(&call_id.to_le_bytes());
                    out.extend_from_slice(&token.to_le_bytes());
                    write_str16(&mut out, extra_data)?;
                }
            }
            Self::Echo {
                seq,
                timestamp_ascii,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: 0x01,
                    reserved0: 0,
                    seq: *seq,
                    user_id: ECHO_USER_ID,
                    token: ECHO_TOKEN,
                    cmd: 5,
                    sub_cmd: 0,
                }
                .encode(&mut out);
                write_str16(&mut out, timestamp_ascii.as_bytes())?;
            }
            Self::RelayPing {
                user_id,
                token,
                session_id,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: 0x01,
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: *token,
                    cmd: 2,
                    sub_cmd: 1,
                }
                .encode(&mut out);
                write_str16(&mut out, session_id.as_bytes())?;
            }
            Self::InCallPingPong {
                seq,
                user_id,
                token,
                sub_cmd,
                body,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: 0x01,
                    reserved0: 0,
                    seq: *seq,
                    user_id: *user_id,
                    token: *token,
                    cmd: 32,
                    sub_cmd: *sub_cmd,
                }
                .encode(&mut out);
                if matches!(sub_cmd, 7..=11 | 16 | 17) {
                    write_str32(&mut out, body)?;
                } else if matches!(sub_cmd, 12 | 13) {
                    write_str16(&mut out, body)?;
                }
            }
            Self::ChangeAddressReq {
                user_id,
                token,
                session_id,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: 0x01,
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: *token,
                    cmd: 14,
                    sub_cmd: 1,
                }
                .encode(&mut out);
                write_str16(&mut out, session_id.as_bytes())?;
            }
            Self::EndCallReq {
                version,
                user_id,
                token,
                sub_cmd,
                call_id,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::REQUEST,
                    version: *version,
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: *token,
                    cmd: 3,
                    sub_cmd: *sub_cmd,
                }
                .encode(&mut out);
                out.extend_from_slice(&call_id.to_le_bytes());
            }
            Self::StatusResp {
                cmd,
                token,
                user_id,
                res_code,
            } => {
                ZrtpHeader {
                    msg_type: MsgType::RESPONSE,
                    version: if *cmd == 3 { 0x7e } else { 0x01 },
                    reserved0: 0,
                    seq: 0,
                    user_id: *user_id,
                    token: *token,
                    cmd: *cmd,
                    sub_cmd: 0,
                }
                .encode(&mut out);
                out.extend_from_slice(&res_code.to_le_bytes());
            }
            Self::GroupControl {
                msg_type,
                version,
                seq,
                user_id,
                token,
                cmd,
                sub_cmd,
                res_code,
                session_id,
                param,
            } => {
                ZrtpHeader {
                    msg_type: *msg_type,
                    version: *version,
                    reserved0: 0,
                    seq: *seq,
                    user_id: *user_id,
                    token: *token,
                    cmd: *cmd,
                    sub_cmd: *sub_cmd,
                }
                .encode(&mut out);
                if let Some(code) = res_code {
                    out.extend_from_slice(&code.to_le_bytes());
                }
                if session_id.is_some() || !param.is_empty() {
                    write_str16(&mut out, session_id.as_deref().unwrap_or("").as_bytes())?;
                    if !param.is_empty() {
                        write_str16(&mut out, param)?;
                    }
                }
            }
            Self::RelayMediaOut {
                media_type,
                token,
                payload,
            } => {
                if payload.len() > MAX_MEDIA_PAYLOAD_LEN {
                    return Err(ZaloError::InvalidArgument(format!(
                        "RelayMediaOut payload too large: {} > {MAX_MEDIA_PAYLOAD_LEN}",
                        payload.len()
                    )));
                }
                out.reserve(5 + payload.len());
                out.push(media_type.as_u8());
                out.extend_from_slice(&token.to_le_bytes());
                out.extend_from_slice(payload);
            }
            Self::RelayRtpIn {
                is_video,
                is_aux,
                payload,
            } => {
                let msg_type = if *is_aux {
                    MsgType::AUX
                } else if *is_video {
                    MsgType::VIDEO_RTP_IN
                } else {
                    MsgType::AUDIO_RTP_IN
                };
                out.reserve(1 + payload.len());
                out.push(msg_type);
                out.extend_from_slice(payload);
            }
            Self::RelayRtcpIn {
                is_video,
                token,
                payload,
            } => {
                if payload.len() > MAX_MEDIA_PAYLOAD_LEN {
                    return Err(ZaloError::InvalidArgument(format!(
                        "RelayRtcpIn payload too large: {} > {MAX_MEDIA_PAYLOAD_LEN}",
                        payload.len()
                    )));
                }
                out.reserve(5 + payload.len());
                out.push(if *is_video {
                    MsgType::VIDEO_RTCP
                } else {
                    MsgType::AUDIO_RTCP
                });
                out.extend_from_slice(&token.to_le_bytes());
                out.extend_from_slice(payload);
            }
            Self::RawControl { header, body } => {
                header.encode(&mut out);
                out.extend_from_slice(body);
            }
        }
        Ok(out)
    }

    /// Decodes a ZRTC UDP datagram or unframed TCP payload.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < MIN_UDP_PACKET_LEN {
            return Err(ZaloError::InvalidArgument(format!(
                "ZRTP packet too short: expected >= {MIN_UDP_PACKET_LEN} bytes, got {}",
                bytes.len()
            )));
        }

        match bytes[0] {
            MsgType::AUDIO_RTP_OUT | MsgType::VIDEO_RTP_OUT => {
                if bytes.len() < 5 {
                    return Err(ZaloError::InvalidArgument(format!(
                        "RelayMediaOut header truncated: {} bytes",
                        bytes.len()
                    )));
                }
                let media_type = if bytes[0] == MsgType::VIDEO_RTP_OUT {
                    RelayMediaOutKind::VideoRtp
                } else {
                    RelayMediaOutKind::AudioRtp
                };
                let token = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
                Ok(Self::RelayMediaOut {
                    media_type,
                    token,
                    payload: bytes[5..].to_vec(),
                })
            }
            MsgType::AUDIO_RTP_IN | MsgType::VIDEO_RTP_IN | MsgType::AUX => Ok(Self::RelayRtpIn {
                is_video: bytes[0] == MsgType::VIDEO_RTP_IN,
                is_aux: bytes[0] == MsgType::AUX,
                payload: bytes[1..].to_vec(),
            }),
            MsgType::AUDIO_RTCP | MsgType::VIDEO_RTCP => {
                if bytes.len() < 5 {
                    return Err(ZaloError::InvalidArgument(format!(
                        "RelayRtcpIn header truncated: {} bytes",
                        bytes.len()
                    )));
                }
                let token = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
                Ok(Self::RelayRtcpIn {
                    is_video: bytes[0] == MsgType::VIDEO_RTCP,
                    token,
                    payload: bytes[5..].to_vec(),
                })
            }
            MsgType::REQUEST | MsgType::RESPONSE | MsgType::P2P => decode_control(bytes),
            other => Err(ZaloError::InvalidArgument(format!(
                "Unknown ZRTC msg_type: 0x{other:02x}"
            ))),
        }
    }
}

fn decode_control(bytes: &[u8]) -> Result<ZrtpPacket> {
    let (header, rest) = ZrtpHeader::decode(bytes)?;
    let mut reader = Reader::new(rest);

    match (header.msg_type, header.cmd, header.sub_cmd) {
        (MsgType::REQUEST, 11 | 12, 1 | 4) => {
            let call_id = reader.read_u32_le()?;
            let partner_id = reader.read_i32_le()?;
            let session_id = reader.read_str16_string()?;
            let extra_data = if reader.remaining() > 0 {
                reader.read_str16_bytes()?.to_vec()
            } else {
                Vec::new()
            };
            Ok(ZrtpPacket::InitZrtpReq {
                is_caller: header.cmd == 11,
                is_group: header.sub_cmd == 4,
                user_id: header.user_id,
                call_id,
                partner_id,
                session_id,
                extra_data,
            })
        }
        (MsgType::RESPONSE, 11 | 12, _) => {
            let res_code = reader.read_i32_le()?;
            let (call_id, token, extra_data) = if res_code == 0 {
                let call_id = reader.read_u32_le()?;
                let token = reader.read_u32_le()?;
                let extra_data = if reader.remaining() > 0 {
                    reader.read_str16_bytes()?.to_vec()
                } else {
                    Vec::new()
                };
                (call_id, token, extra_data)
            } else {
                (0, 0, Vec::new())
            };
            Ok(ZrtpPacket::InitZrtpResp {
                cmd: header.cmd,
                user_id: header.user_id,
                res_code,
                call_id,
                token,
                extra_data,
            })
        }
        (MsgType::REQUEST, 5, 0) => {
            let timestamp_ascii = reader.read_str16_string()?;
            Ok(ZrtpPacket::Echo {
                seq: header.seq,
                timestamp_ascii,
            })
        }
        (MsgType::REQUEST, 2, 1) => {
            let session_id = reader.read_str16_string()?;
            Ok(ZrtpPacket::RelayPing {
                user_id: header.user_id,
                token: header.token,
                session_id,
            })
        }
        (MsgType::REQUEST, 32, sub_cmd) => {
            let body = if matches!(sub_cmd, 7..=11 | 16 | 17) {
                reader.read_str32_bytes()?.to_vec()
            } else if matches!(sub_cmd, 12 | 13) {
                reader.read_str16_bytes()?.to_vec()
            } else {
                Vec::new()
            };
            Ok(ZrtpPacket::InCallPingPong {
                seq: header.seq,
                user_id: header.user_id,
                token: header.token,
                sub_cmd,
                body,
            })
        }
        (MsgType::REQUEST, 14, 1) => {
            let session_id = reader.read_str16_string()?;
            Ok(ZrtpPacket::ChangeAddressReq {
                user_id: header.user_id,
                token: header.token,
                session_id,
            })
        }
        (MsgType::REQUEST, 3, _) => {
            let call_id = reader.read_u32_le()?;
            Ok(ZrtpPacket::EndCallReq {
                version: header.version,
                user_id: header.user_id,
                token: header.token,
                sub_cmd: header.sub_cmd,
                call_id,
            })
        }
        (MsgType::RESPONSE, 3 | 14, _) => {
            let res_code = reader.read_i32_le()?;
            Ok(ZrtpPacket::StatusResp {
                cmd: header.cmd,
                token: header.token,
                user_id: header.user_id,
                res_code,
            })
        }
        (MsgType::REQUEST | MsgType::RESPONSE, 33 | 51, _) => {
            let res_code = if header.msg_type == MsgType::RESPONSE {
                Some(reader.read_i32_le()?)
            } else {
                None
            };
            let (session_id, param) = if reader.remaining() > 0 {
                let sid = reader.read_str16_string()?;
                let session_id = if sid.is_empty() { None } else { Some(sid) };
                let param = if reader.remaining() > 0 {
                    reader.read_str16_bytes()?.to_vec()
                } else {
                    Vec::new()
                };
                (session_id, param)
            } else {
                (None, Vec::new())
            };
            Ok(ZrtpPacket::GroupControl {
                msg_type: header.msg_type,
                version: header.version,
                seq: header.seq,
                user_id: header.user_id,
                token: header.token,
                cmd: header.cmd,
                sub_cmd: header.sub_cmd,
                res_code,
                session_id,
                param,
            })
        }
        _ => Ok(ZrtpPacket::RawControl {
            header,
            body: rest.to_vec(),
        }),
    }
}

/// Frames a ZRTC packet for TCP transport by prepending `u32_le((packet_bytes.len() + 4) as u32)`.
pub fn encode_tcp_frame(packet_bytes: &[u8]) -> Result<Vec<u8>> {
    if packet_bytes.is_empty() || packet_bytes.len() > MAX_TCP_PAYLOAD_LEN {
        return Err(ZaloError::InvalidArgument(format!(
            "Invalid ZRTC TCP payload length: {} (expected 1..={MAX_TCP_PAYLOAD_LEN})",
            packet_bytes.len()
        )));
    }
    let total_len = (packet_bytes.len() + 4) as u32;
    let mut framed = Vec::with_capacity(packet_bytes.len() + 4);
    framed.extend_from_slice(&total_len.to_le_bytes());
    framed.extend_from_slice(packet_bytes);
    Ok(framed)
}

/// Streaming decoder for `u32_le(total_len)`-framed ZRTC TCP packets (`5 <= total_len <= 1500`).
#[derive(Debug, Default)]
pub struct TcpFrameDecoder {
    buf: Vec<u8>,
}

impl TcpFrameDecoder {
    /// Creates an empty [`TcpFrameDecoder`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends raw bytes read from a TCP stream into the internal buffer.
    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// Returns the number of buffered unconsumed bytes.
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// Attempts to extract the next complete payload frame (without the 4-byte length prefix).
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let total_len =
            u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if !(5..=MAX_UDP_DATAGRAM_LEN).contains(&total_len) {
            return Err(ZaloError::InvalidArgument(format!(
                "Invalid ZRTC TCP frame length: {total_len} (expected 5..={MAX_UDP_DATAGRAM_LEN})"
            )));
        }
        if self.buf.len() < total_len {
            return Ok(None);
        }
        let payload = self.buf[4..total_len].to_vec();
        self.buf.drain(..total_len);
        Ok(Some(payload))
    }

    /// Pushes `chunk` and drains all complete frames currently available.
    pub fn decode_frames(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.push(chunk);
        let mut frames = Vec::new();
        while let Some(frame) = self.next_frame()? {
            frames.push(frame);
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_zrtp_req_exact_bytes_caller_callee_and_group() {
        let caller = ZrtpPacket::InitZrtpReq {
            is_caller: true,
            is_group: false,
            user_id: 0x1122_3344,
            call_id: 0x5566_7788,
            partner_id: -1,
            session_id: "abc".into(),
            extra_data: Vec::new(),
        };
        let encoded_caller = caller.encode().unwrap();
        let expected_caller: Vec<u8> = vec![
            0x01, 0x7e, // msg_type, version
            0x00, 0x00, 0x00, 0x00, // reserved0
            0x00, 0x00, 0x00, 0x00, // seq
            0x44, 0x33, 0x22, 0x11, // user_id LE
            0x00, 0x00, 0x00, 0x00, // token
            0x0b, 0x00, // cmd = 11 LE
            0x01, // sub_cmd = 1
            0x88, 0x77, 0x66, 0x55, // call_id LE
            0xff, 0xff, 0xff, 0xff, // partner_id = -1 LE
            0x03, 0x00, b'a', b'b', b'c', // str16("abc")
        ];
        assert_eq!(encoded_caller, expected_caller);
        assert_eq!(ZrtpPacket::decode(&encoded_caller).unwrap(), caller);

        let callee = ZrtpPacket::InitZrtpReq {
            is_caller: false,
            is_group: false,
            user_id: 1001,
            call_id: 2002,
            partner_id: 3003,
            session_id: "sess".into(),
            extra_data: vec![0xaa, 0xbb],
        };
        let encoded_callee = callee.encode().unwrap();
        assert_eq!(u16::from_le_bytes([encoded_callee[18], encoded_callee[19]]), 12);
        assert_eq!(encoded_callee[20], 1);
        assert_eq!(ZrtpPacket::decode(&encoded_callee).unwrap(), callee);

        let group = ZrtpPacket::InitZrtpReq {
            is_caller: true,
            is_group: true,
            user_id: 42,
            call_id: 0,
            partner_id: 0,
            session_id: "grp-1".into(),
            extra_data: vec![0x00, 0x03, 0x00, 0x01],
        };
        let encoded_group = group.encode().unwrap();
        assert_eq!(encoded_group[1], 0x7e);
        assert_eq!(encoded_group[20], 4);
        assert_eq!(&encoded_group[21..29], &[0u8; 8]);
        assert_eq!(&encoded_group[29..36], &[5, 0, b'g', b'r', b'p', b'-', b'1']);
        assert_eq!(&encoded_group[36..], &[4, 0, 0x00, 0x03, 0x00, 0x01]);
        assert_eq!(ZrtpPacket::decode(&encoded_group).unwrap(), group);
    }

    #[test]
    fn init_zrtp_req_rejects_empty_session_id() {
        for is_group in [false, true] {
            let pkt = ZrtpPacket::InitZrtpReq {
                is_caller: true,
                is_group,
                user_id: 1001,
                call_id: 2002,
                partner_id: 3003,
                session_id: String::new(),
                extra_data: Vec::new(),
            };
            let err = pkt.encode().unwrap_err();
            assert!(
                matches!(err, ZaloError::InvalidArgument(ref msg) if msg == "InitZrtpReq session_id cannot be empty"),
                "unexpected error: {err:?}"
            );
        }
    }

    #[test]
    fn init_zrtp_resp_and_status_resp_roundtrip() {
        let ok_resp = ZrtpPacket::InitZrtpResp {
            cmd: 11,
            user_id: 777,
            res_code: 0,
            call_id: 888,
            token: 0xdead_beef,
            extra_data: vec![1, 2, 3],
        };
        let ok_bytes = ok_resp.encode().unwrap();
        assert_eq!(ok_bytes[0], MsgType::RESPONSE);
        assert_eq!(ok_bytes[1], 0x7e);
        assert_eq!(ZrtpPacket::decode(&ok_bytes).unwrap(), ok_resp);

        let err_resp = ZrtpPacket::InitZrtpResp {
            cmd: 12,
            user_id: 777,
            res_code: -5,
            call_id: 0,
            token: 0,
            extra_data: Vec::new(),
        };
        let err_bytes = err_resp.encode().unwrap();
        assert_eq!(err_bytes.len(), 25);
        assert_eq!(ZrtpPacket::decode(&err_bytes).unwrap(), err_resp);

        let status = ZrtpPacket::StatusResp {
            cmd: 14,
            token: 0x1234_5678,
            user_id: 99,
            res_code: 0,
        };
        let status_bytes = status.encode().unwrap();
        assert_eq!(status_bytes.len(), 25);
        assert_eq!(ZrtpPacket::decode(&status_bytes).unwrap(), status);
    }

    #[test]
    fn echo_relay_ping_in_call_ping_pong_and_end_call_bytes() {
        let echo = ZrtpPacket::Echo {
            seq: 9,
            timestamp_ascii: "1700000000123".into(),
        };
        let echo_bytes = echo.encode().unwrap();
        assert_eq!(echo_bytes[0], 0x01);
        assert_eq!(echo_bytes[1], 0x01);
        assert_eq!(
            u32::from_le_bytes(echo_bytes[10..14].try_into().unwrap()),
            ECHO_USER_ID
        );
        assert_eq!(
            u32::from_le_bytes(echo_bytes[14..18].try_into().unwrap()),
            ECHO_TOKEN
        );
        assert_eq!(u16::from_le_bytes([echo_bytes[18], echo_bytes[19]]), 5);
        assert_eq!(echo_bytes[20], 0);
        assert_eq!(ZrtpPacket::decode(&echo_bytes).unwrap(), echo);

        let ping = ZrtpPacket::RelayPing {
            user_id: 100,
            token: 200,
            session_id: "s-abc".into(),
        };
        let ping_bytes = ping.encode().unwrap();
        assert_eq!(u16::from_le_bytes([ping_bytes[18], ping_bytes[19]]), 2);
        assert_eq!(ping_bytes[20], 1);
        assert_eq!(ZrtpPacket::decode(&ping_bytes).unwrap(), ping);

        let cmd32_ping = ZrtpPacket::InCallPingPong {
            seq: 17,
            user_id: 101,
            token: 202,
            sub_cmd: 11,
            body: b"ping-body".to_vec(),
        };
        let cmd32_bytes = cmd32_ping.encode().unwrap();
        assert_eq!(u16::from_le_bytes([cmd32_bytes[18], cmd32_bytes[19]]), 32);
        assert_eq!(cmd32_bytes[20], 11);
        assert_eq!(
            u32::from_le_bytes(cmd32_bytes[21..25].try_into().unwrap()),
            9
        );
        assert_eq!(&cmd32_bytes[25..], b"ping-body");
        assert_eq!(ZrtpPacket::decode(&cmd32_bytes).unwrap(), cmd32_ping);

        let cmd32_str16 = ZrtpPacket::InCallPingPong {
            seq: 18,
            user_id: 101,
            token: 202,
            sub_cmd: 12,
            body: b"xy".to_vec(),
        };
        let cmd32_str16_bytes = cmd32_str16.encode().unwrap();
        assert_eq!(&cmd32_str16_bytes[21..], &[2, 0, b'x', b'y']);
        assert_eq!(ZrtpPacket::decode(&cmd32_str16_bytes).unwrap(), cmd32_str16);

        let cmd32_other = ZrtpPacket::InCallPingPong {
            seq: 19,
            user_id: 101,
            token: 202,
            sub_cmd: 99,
            body: Vec::new(),
        };
        let cmd32_other_bytes = cmd32_other.encode().unwrap();
        assert_eq!(cmd32_other_bytes.len(), 21);
        assert_eq!(ZrtpPacket::decode(&cmd32_other_bytes).unwrap(), cmd32_other);

        let end_call = ZrtpPacket::EndCallReq {
            version: 0x7e,
            user_id: 55,
            token: 66,
            sub_cmd: 0,
            call_id: 77,
        };
        let end_bytes = end_call.encode().unwrap();
        assert_eq!(end_bytes.len(), 25);
        assert_eq!(u16::from_le_bytes([end_bytes[18], end_bytes[19]]), 3);
        assert_eq!(ZrtpPacket::decode(&end_bytes).unwrap(), end_call);

        let chg_addr = ZrtpPacket::ChangeAddressReq {
            user_id: 55,
            token: 66,
            session_id: "sess".into(),
        };
        let chg_bytes = chg_addr.encode().unwrap();
        assert_eq!(ZrtpPacket::decode(&chg_bytes).unwrap(), chg_addr);

        let grp_push = ZrtpPacket::GroupControl {
            msg_type: MsgType::REQUEST,
            version: 0x7e,
            seq: 3,
            user_id: 11,
            token: 22,
            cmd: 51,
            sub_cmd: 2,
            res_code: None,
            session_id: Some("grp".into()),
            param: vec![9, 8],
        };
        let grp_bytes = grp_push.encode().unwrap();
        assert_eq!(ZrtpPacket::decode(&grp_bytes).unwrap(), grp_push);
    }

    #[test]
    fn asymmetric_media_headers_and_bounds() {
        let out_audio = ZrtpPacket::RelayMediaOut {
            media_type: RelayMediaOutKind::AudioRtp,
            token: 0x1122_3344,
            payload: vec![0x80, 0x6f, 0x00, 0x01],
        };
        let out_bytes = out_audio.encode().unwrap();
        assert_eq!(out_bytes, vec![0x03, 0x44, 0x33, 0x22, 0x11, 0x80, 0x6f, 0x00, 0x01]);
        assert_eq!(ZrtpPacket::decode(&out_bytes).unwrap(), out_audio);

        let in_video_wire = vec![0x0e, 0x80, 0x60, 0x01, 0x02];
        let decoded_in = ZrtpPacket::decode(&in_video_wire).unwrap();
        assert_eq!(
            decoded_in,
            ZrtpPacket::RelayRtpIn {
                is_video: true,
                is_aux: false,
                payload: vec![0x80, 0x60, 0x01, 0x02],
            }
        );
        assert!(decoded_in.is_rtp());
        assert!(!decoded_in.is_rtcp());
        assert_eq!(decoded_in.encode().unwrap(), in_video_wire);

        let in_aux_wire = vec![0x07, 0x01, 0x02, 0x03];
        assert_eq!(
            ZrtpPacket::decode(&in_aux_wire).unwrap(),
            ZrtpPacket::RelayRtpIn {
                is_video: false,
                is_aux: true,
                payload: vec![0x01, 0x02, 0x03],
            }
        );

        let out_rtcp = ZrtpPacket::RelayMediaOut {
            media_type: RelayMediaOutKind::VideoRtcp,
            token: 0xaabb_ccdd,
            payload: vec![0x80, 0xc9, 0x00, 0x01],
        };
        let rtcp_wire = out_rtcp.encode().unwrap();
        assert_eq!(rtcp_wire[0], 0x0f);
        assert_eq!(&rtcp_wire[1..5], &[0xdd, 0xcc, 0xbb, 0xaa]);
        let decoded_rtcp = ZrtpPacket::decode(&rtcp_wire).unwrap();
        assert_eq!(
            decoded_rtcp,
            ZrtpPacket::RelayRtcpIn {
                is_video: true,
                token: 0xaabb_ccdd,
                payload: vec![0x80, 0xc9, 0x00, 0x01],
            }
        );
        assert!(decoded_rtcp.is_rtcp());
        assert_eq!(decoded_rtcp.into_payload().unwrap(), vec![0x80, 0xc9, 0x00, 0x01]);

        let oversized = ZrtpPacket::RelayMediaOut {
            media_type: RelayMediaOutKind::AudioRtp,
            token: 1,
            payload: vec![0u8; MAX_MEDIA_PAYLOAD_LEN + 1],
        };
        assert!(oversized.encode().is_err());
        assert!(ZrtpPacket::decode(&[0x04, 0x01, 0x02]).is_err());
        assert!(ZrtpPacket::decode(&[0x7f, 0x01, 0x02, 0x03]).is_err());
    }

    #[test]
    fn tcp_framing_split_concatenated_and_invalid_bounds() {
        let p1 = b"first-packet";
        let p2 = b"second-packet-longer";
        let f1 = encode_tcp_frame(p1).unwrap();
        let f2 = encode_tcp_frame(p2).unwrap();
        assert_eq!(u32::from_le_bytes(f1[..4].try_into().unwrap()), (p1.len() + 4) as u32);

        let mut combined = Vec::new();
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2);

        let mut dec = TcpFrameDecoder::new();
        let mut got = Vec::new();
        for chunk in combined.chunks(5) {
            got.extend(dec.decode_frames(chunk).unwrap());
        }
        assert_eq!(dec.buffered_len(), 0);
        assert_eq!(got, vec![p1.to_vec(), p2.to_vec()]);

        assert!(encode_tcp_frame(&[]).is_err());
        assert!(encode_tcp_frame(&vec![0u8; MAX_TCP_PAYLOAD_LEN + 1]).is_err());
        assert!(encode_tcp_frame(&vec![0u8; MAX_TCP_PAYLOAD_LEN]).is_ok());

        let mut bad_small = TcpFrameDecoder::new();
        bad_small.push(&4u32.to_le_bytes());
        assert!(bad_small.next_frame().is_err());

        let mut bad_large = TcpFrameDecoder::new();
        bad_large.push(&1501u32.to_le_bytes());
        assert!(bad_large.next_frame().is_err());
    }
}
