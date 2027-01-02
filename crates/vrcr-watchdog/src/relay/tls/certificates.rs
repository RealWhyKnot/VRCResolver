use super::*;

pub fn thumbprint(der: &[u8]) -> String {
    hex::encode_upper(Sha1::digest(der))
}

pub(super) fn unix(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        Err(error) => -i64::try_from(error.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

pub(super) fn year_month_day(time: SystemTime) -> Result<(i32, u8, u8), String> {
    let utc_stamp = UtcStamp::at(time);
    let year = i32::try_from(utc_stamp.year)
        .map_err(|error| format!("convert certificate year: {error}"))?;
    let month = u8::try_from(utc_stamp.month)
        .map_err(|error| format!("convert certificate month: {error}"))?;
    let day =
        u8::try_from(utc_stamp.day).map_err(|error| format!("convert certificate day: {error}"))?;
    Ok((year, month, day))
}

pub fn generate(now: SystemTime) -> Result<CertMaterial, String> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|error| format!("generate certificate key: {error}"))?;
    let mut parameters =
        CertificateParams::new(vec![GATEWAY_HOST.to_owned(), "localhost".to_owned()])
            .map_err(|error| format!("set certificate names: {error}"))?;
    parameters
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, GATEWAY_HOST);
    parameters.distinguished_name = dn;
    parameters.is_ca = IsCa::ExplicitNoCa;
    parameters.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    parameters.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let (year, month, day) = year_month_day(now - DAY)?;
    parameters.not_before = date_time_ymd(year, month, day);
    let (year, month, day) =
        year_month_day(now + DAY * u32::try_from(VALIDITY_DAYS).unwrap_or(u32::MAX))?;
    parameters.not_after = date_time_ymd(year, month, day);
    let cert = parameters
        .self_signed(&key)
        .map_err(|error| format!("sign certificate: {error}"))?;
    Ok(CertMaterial {
        cert_der: cert.der().to_vec(),
        key_der: key.serialize_der(),
    })
}

fn parse_and_inspect(
    der: &[u8],
) -> Result<(CertFacts, x509_parser::certificate::X509Certificate<'_>), String> {
    let (rest, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|error| format!("decode certificate: {error}"))?;
    if !rest.is_empty() {
        return Err("trailing bytes after certificate".to_owned());
    }
    let cn_matches = cert.subject().iter_common_name().any(|cn| {
        cn.as_str()
            .is_ok_and(|value| value.eq_ignore_ascii_case(GATEWAY_HOST))
    });
    let ours = cn_matches && cert.subject().as_raw() == cert.issuer().as_raw();
    let ca = cert
        .basic_constraints()
        .map_err(|error| format!("read certificate basic constraints: {error}"))?
        .is_some_and(|basic_extension| basic_extension.value.ca);
    let server_authentication_only = cert
        .extended_key_usage()
        .map_err(|error| format!("read certificate key usage: {error}"))?
        .is_some_and(|usage_extension| {
            let key_usage = usage_extension.value;
            key_usage.server_auth
                && !key_usage.any
                && !key_usage.client_auth
                && !key_usage.code_signing
                && !key_usage.email_protection
                && !key_usage.time_stamping
                && !key_usage.ocsp_signing
                && key_usage.other.is_empty()
        });
    let mut dns_names = Vec::new();
    let mut ips = Vec::new();
    if let Some(san) = cert
        .subject_alternative_name()
        .map_err(|error| format!("read certificate alternative names: {error}"))?
    {
        for name in &san.value.general_names {
            match name {
                GeneralName::DNSName(dns_name) => dns_names.push((*dns_name).to_owned()),
                GeneralName::IPAddress(raw) => match raw.len() {
                    4 => ips.push(IpAddr::from(<[u8; 4]>::try_from(*raw).unwrap_or_default())),
                    16 => ips.push(IpAddr::from(<[u8; 16]>::try_from(*raw).unwrap_or_default())),
                    _ => return Err("malformed IP address in subjectAltName".to_owned()),
                },
                _ => return Err("unexpected subjectAltName entry".to_owned()),
            }
        }
    }
    let facts = CertFacts {
        ours,
        ca,
        server_authentication_only,
        not_before: cert.validity().not_before.timestamp(),
        not_after: cert.validity().not_after.timestamp(),
        dns_names,
        ips,
    };
    Ok((facts, cert))
}

pub fn inspect(der: &[u8]) -> Result<CertFacts, String> {
    parse_and_inspect(der).map(|(facts, _)| facts)
}

pub fn is_ours(der: &[u8]) -> bool {
    inspect(der).is_ok_and(|cert_facts| cert_facts.ours)
}

pub fn usable(facts: &CertFacts, now: SystemTime) -> bool {
    facts.ours && facts.not_before <= unix(now) && facts.not_after > unix(now + MIN_REMAINING)
}

pub fn validate_for_trust(der: &[u8], now: SystemTime) -> Result<CertFacts, String> {
    let (facts, cert) = parse_and_inspect(der)?;
    if !facts.ours {
        return Err(format!(
            "certificate is not a self-issued {GATEWAY_HOST} certificate"
        ));
    }
    cert.verify_signature(None)
        .map_err(|error| format!("certificate signature is invalid: {error}"))?;
    if facts.ca {
        return Err("certificate is a CA".to_owned());
    }
    if cert
        .key_usage()
        .map_err(|error| format!("read certificate key usage: {error}"))?
        .is_some_and(|usage| usage.value.key_cert_sign() || usage.value.crl_sign())
    {
        return Err("certificate key usage allows signing certificates".to_owned());
    }
    if !facts.server_authentication_only {
        return Err("certificate is not limited to server authentication".to_owned());
    }
    let allowed_dns = |detail: &String| {
        detail.eq_ignore_ascii_case(GATEWAY_HOST) || detail.eq_ignore_ascii_case("localhost")
    };
    if facts.dns_names.is_empty() || !facts.dns_names.iter().all(allowed_dns) {
        return Err("certificate names hosts other than the local relay".to_owned());
    }
    if !facts
        .ips
        .iter()
        .all(|ip| *ip == IpAddr::V4(Ipv4Addr::LOCALHOST))
    {
        return Err("certificate names addresses other than 127.0.0.1".to_owned());
    }
    if facts.not_after <= unix(now + MIN_REMAINING) {
        return Err("certificate expires within 30 days".to_owned());
    }
    let max_days = i64::try_from(VALIDITY_DAYS + 2).unwrap_or(i64::MAX);
    if facts.not_after > unix(now) + max_days * 86_400 {
        return Err("certificate validity is longer than expected".to_owned());
    }
    if facts.not_before > unix(now) {
        return Err("certificate is not yet valid".to_owned());
    }
    Ok(facts)
}

pub(super) fn write_atomic(path: &Path, data: &[u8], private: bool) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let temporary = PathBuf::from(temporary);
    let written = write_file_bytes(&temporary, data, private);
    if let Err(error) = written.and_then(|()| fs::rename(&temporary, path)) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn write_file_bytes(path: &Path, data: &[u8], private: bool) -> io::Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if private {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.flush()
}

pub fn server_config(material: &CertMaterial) -> Result<Arc<rustls::ServerConfig>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("select TLS protocol versions: {error}"))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(material.cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(material.key_der.clone())),
        )
        .map_err(|error| format!("configure TLS certificate: {error}"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}
