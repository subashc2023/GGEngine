gg_diag::codes! {
    /// The relay listens at its address, with its limits; or, as an error, it can't, and ends.
    RELAY_START = "relay.start";
    /// A temporary relay reached its idle timeout and is shutting down.
    RELAY_IDLE = "relay.idle";
    /// The relay rotated its TLS identity or kept the last working certificate and key.
    RELAY_TLS = "relay.tls";
    /// A game host rotated its registration certificate or kept the last working one.
    RELAY_HOST_TLS = "relay.host_tls";
    /// The scheduled job checked, published or confirmed a relay or game host certificate.
    RELAY_RENEWAL = "relay.renewal";
    /// The relay reloaded host trust, kept the previous files or withdrew registrations.
    RELAY_TRUST = "relay.trust";
    /// A relay or host certificate needs attention.
    RELAY_CERTIFICATE = "relay.certificate";
    /// A host revocation list is due for renewal or outside its validity period.
    RELAY_CRL = "relay.crl";
    /// The relay refused an older or conflicting host revocation list.
    RELAY_CRL_ROLLBACK = "relay.crl_rollback";
    /// The relay checked, loaded or saved its persistent revocation history.
    RELAY_CRL_STATE = "relay.crl_state";
    /// The relay listens on IPv4 only, because IPv6 can't be bound.
    RELAY_IPV6 = "relay.ipv6";
    /// The relay can't accept a connection, or start its thread.
    RELAY_ACCEPT = "relay.accept";
    /// The relay refused a connection, or closed one that sent no line it takes.
    RELAY_REFUSED = "relay.refused";
    /// The OS gave the relay no random numbers for a lease, a ticket or a pair's tokens.
    RELAY_RANDOM = "relay.random";
    /// The relay paired a host and a joiner, and carries their bytes.
    RELAY_PAIRED = "relay.paired";
    /// The relay holds back an end's stream, or drops its datagrams, past its rate.
    RELAY_LIMITED = "relay.limited";
    /// A pair ended, with what the relay carried for each end.
    RELAY_ENDED = "relay.ended";
    /// The relay can't read a datagram, or send a bind's answer.
    RELAY_DATAGRAMS = "relay.datagrams";
}
