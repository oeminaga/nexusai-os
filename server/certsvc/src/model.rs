use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TenantScope {
    tenant_id: Uuid,
}

impl TenantScope {
    pub const fn new(tenant_id: Uuid) -> Self {
        Self { tenant_id }
    }

    pub const fn tenant_id(self) -> Uuid {
        self.tenant_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Operator,
    HospitalAdmin,
    HospitalApprover,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::HospitalAdmin => "hospital_admin",
            Self::HospitalApprover => "hospital_approver",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "operator" => Some(Self::Operator),
            "hospital_admin" => Some(Self::HospitalAdmin),
            "hospital_approver" => Some(Self::HospitalApprover),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateKind {
    Board,
    Workstation,
    Recovery,
}

impl CertificateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::Workstation => "workstation",
            Self::Recovery => "recovery",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "board" => Some(Self::Board),
            "workstation" => Some(Self::Workstation),
            "recovery" => Some(Self::Recovery),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleMetadata {
    pub tenant_id: Uuid,
    pub group_id: Uuid,
    pub seq: i64,
    pub issued_at: OffsetDateTime,
    pub not_after: OffsetDateTime,
}
