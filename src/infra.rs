//! The platform file turned into a CloudFormation template: everything jobs run on
//! (cluster, task definition, function, roles, log groups, schedule group, the history
//! bucket) and who is told when one fails. `ucnb jobs infra` prints it; deploying it is
//! the platform team's own pipeline's work.
//!
//! Resources are named from the ARNs already in the platform file, so the schedules
//! `ucnb jobs apply` makes point at what this template makes.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::schedule::Infra;

/// The levels a job's `importance` can be, loudest first.
pub const LEVELS: [&str; 4] = ["critical", "high", "normal", "low"];
/// What SNS can deliver to without more resources. Slack: a channel's email address, or
/// through PagerDuty.
const PROTOCOLS: [&str; 5] = ["email", "email-json", "https", "sms", "sqs"];

/// Everything wrong with the `stack` section. Each starts with the file.
pub fn problems(infra: &Infra) -> Vec<String> {
    let Some(stack) = &infra.stack else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut say = |problem: String| out.push(format!("infra/platform.yaml: stack: {problem}"));
    if stack.image.trim().is_empty() {
        say("image must be the job image's address in ECR".into());
    }
    // What is made is named from these: each must be a name and no more.
    let plain = |name: &str| !name.is_empty() && !name.contains([':', '/']);
    if let Some(lambda) = &infra.lambda
        && !lambda
            .function
            .split_once(":function:")
            .is_some_and(|(_, name)| plain(name))
    {
        say(format!(
            "lambda.function {:?} must end in :function:<name>, with no alias or version",
            lambda.function
        ));
    }
    if let Some(fargate) = &infra.fargate {
        for (what, arn, marker) in [
            ("cluster", &fargate.cluster, "cluster/"),
            (
                "task_definition",
                &fargate.task_definition,
                "task-definition/",
            ),
        ] {
            if !arn.split_once(marker).is_some_and(|(_, name)| plain(name)) {
                say(format!(
                    "fargate.{what} {arn:?} must end in {marker}<name>, with no revision"
                ));
            }
        }
    }
    if !infra.scheduler_role.contains(":role/") {
        say(format!(
            "scheduler_role {:?} must be a role's ARN",
            infra.scheduler_role
        ));
    }
    if let Some(network) = &stack.network {
        let prefix = network
            .cidr
            .split_once('/')
            .and_then(|(_, bits)| bits.parse::<u8>().ok());
        if !prefix.is_some_and(|bits| (16..=22).contains(&bits)) {
            say(format!(
                "network: cidr {:?} must be a block from /16 to /22, such as 10.40.0.0/16",
                network.cidr
            ));
        }
        if !(1..=3).contains(&network.zones) {
            say("network: zones must be 1, 2 or 3".into());
        }
    }
    // Each thing a job may reach is named: nothing is given by a bare wildcard.
    for secret in &stack.access.secrets {
        // The six characters AWS adds may be wildcards; nothing else may.
        let named = secret.strip_suffix("-??????").unwrap_or(secret);
        let name = named.split_once(":secret:").map_or("", |(_, name)| name);
        if !secret.starts_with("arn:") || name.is_empty() || named.contains(['*', '?']) {
            say(format!(
                "access: secrets: {secret:?} must be one secret's ARN (its end may be -??????)"
            ));
        }
    }
    for place in stack.access.read.iter().chain(&stack.access.write) {
        let bucket = place.split('/').next().unwrap_or_default();
        if bucket.is_empty() || place.contains(['*', '?', ':']) {
            say(format!(
                "access: {place:?} must be a bucket's name, or bucket/prefix, with no wildcards"
            ));
        }
    }
    for (level, subscribers) in &stack.alerts {
        if subscribers.is_empty() {
            say(format!(
                "alerts: {level}: name someone to tell, or leave the level out"
            ));
        }
        if !LEVELS.contains(&level.as_str()) {
            say(format!(
                "alerts: {level:?} is not an importance: use one of {}",
                LEVELS.join(", ")
            ));
        }
        for subscriber in subscribers {
            if !PROTOCOLS.contains(&subscriber.protocol.as_str()) {
                say(format!(
                    "alerts: {level}: protocol {:?} must be one of {}",
                    subscriber.protocol,
                    PROTOCOLS.join(", ")
                ));
            }
        }
    }
    out
}

/// The name in an ARN: what follows `marker` (`:function:`, `cluster/`, …). `problems`
/// has refused an ARN that says more than a name (an alias, a revision).
fn name_in<'a>(arn: &'a str, marker: &str) -> &'a str {
    arn.split_once(marker).map_or(arn, |(_, name)| name)
}

fn role(name: Option<&str>, service: &str, managed: Vec<Value>, statements: Vec<Value>) -> Value {
    let mut properties = json!({
        "AssumeRolePolicyDocument": {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow",
            "Principal": {"Service": service},
            "Action": "sts:AssumeRole",
        }]},
    });
    if let Some(name) = name {
        // `platform/ucnb-scheduler` is the role ucnb-scheduler at the path /platform/.
        let (path, name) = name
            .rsplit_once('/')
            .map_or(("", name), |(path, name)| (path, name));
        properties["RoleName"] = json!(name);
        if !path.is_empty() {
            properties["Path"] = json!(format!("/{path}/"));
        }
    }
    if !managed.is_empty() {
        properties["ManagedPolicyArns"] = json!(managed);
    }
    if !statements.is_empty() {
        properties["Policies"] = json!([{
            "PolicyName": "ucnb",
            "PolicyDocument": {"Version": "2012-10-17", "Statement": statements},
        }]);
    }
    json!({"Type": "AWS::IAM::Role", "Properties": properties})
}

fn aws_policy(path: &str) -> Value {
    json!({"Fn::Sub": format!("arn:${{AWS::Partition}}:iam::aws:policy/{path}")})
}

/// The template, as JSON (which CloudFormation takes as it takes YAML).
pub fn template(infra: &Infra) -> Result<Value> {
    let stack = infra
        .stack
        .as_ref()
        .context("infra/platform.yaml has no stack section: what to make")?;
    if let Some(problem) = problems(infra).first() {
        bail!("{problem}");
    }
    let group = &infra.schedule_group;
    let mut made = Map::new();
    let mut add = |name: &str, resource: Value| {
        made.insert(name.to_owned(), resource);
    };
    let get = |name: &str, what: &str| json!({"Fn::GetAtt": [name, what]});
    let logs = |name: String| {
        json!({"Type": "AWS::Logs::LogGroup", "Properties": {
            "LogGroupName": name, "RetentionInDays": stack.log_retention_days,
        }})
    };

    // What a job itself may do: the policies named, what `access` names, and the run
    // history if it is here.
    let job_policies: Vec<Value> = stack.job_policies.iter().map(|arn| json!(arn)).collect();
    let mut job_may = Vec::new();
    if !stack.access.secrets.is_empty() {
        job_may.push(json!({
            "Effect": "Allow", "Action": "secretsmanager:GetSecretValue", "Resource": stack.access.secrets,
        }));
    }
    let s3 = |rest: &str| json!({"Fn::Sub": format!("arn:${{AWS::Partition}}:s3:::{rest}")});
    for (places, actions) in [
        (&stack.access.read, vec!["s3:GetObject"]),
        (
            &stack.access.write,
            vec!["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
        ),
    ] {
        for place in places {
            let (bucket, prefix) = place.split_once('/').unwrap_or((place, ""));
            let mut list =
                json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": s3(bucket)});
            if !prefix.is_empty() {
                list["Condition"] = json!({"StringLike": {"s3:prefix": [format!("{prefix}*")]}});
            }
            job_may.push(list);
            job_may.push(json!({
                "Effect": "Allow", "Action": actions, "Resource": s3(&format!("{bucket}/{prefix}*")),
            }));
        }
    }
    if let Some(bucket) = &stack.history_bucket {
        add(
            "HistoryBucket",
            json!({
                "Type": "AWS::S3::Bucket",
                // The history outlives the stack.
                "DeletionPolicy": "Retain",
                "UpdateReplacePolicy": "Retain",
                "Properties": {
                    "BucketName": bucket,
                    "PublicAccessBlockConfiguration": {
                        "BlockPublicAcls": true, "BlockPublicPolicy": true,
                        "IgnorePublicAcls": true, "RestrictPublicBuckets": true,
                    },
                    "BucketEncryption": {"ServerSideEncryptionConfiguration": [
                        {"ServerSideEncryptionByDefault": {"SSEAlgorithm": "AES256"}},
                    ]},
                },
            }),
        );
        // Only over TLS.
        add(
            "HistoryBucketPolicy",
            json!({"Type": "AWS::S3::BucketPolicy", "Properties": {
                "Bucket": {"Ref": "HistoryBucket"},
                "PolicyDocument": {"Version": "2012-10-17", "Statement": [{
                    "Effect": "Deny",
                    "Principal": "*",
                    "Action": "s3:*",
                    "Resource": [get("HistoryBucket", "Arn"), {"Fn::Sub": "${HistoryBucket.Arn}/*"}],
                    "Condition": {"Bool": {"aws:SecureTransport": "false"}},
                }]},
            }}),
        );
        job_may.push(json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": get("HistoryBucket", "Arn")}));
        job_may.push(json!({
            "Effect": "Allow",
            "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
            "Resource": {"Fn::Sub": "${HistoryBucket.Arn}/*"},
        }));
    }

    add(
        "ScheduleGroup",
        json!({"Type": "AWS::Scheduler::ScheduleGroup", "Properties": {"Name": group}}),
    );
    // What the scheduler may start, and nothing else.
    let mut scheduler_may = Vec::new();
    // The log groups a failure is looked for in.
    let mut log_groups = Vec::new();

    if let Some(lambda) = &infra.lambda {
        let function = name_in(&lambda.function, ":function:");
        add("FunctionLogs", logs(format!("/aws/lambda/{function}")));
        let mut managed = vec![aws_policy("service-role/AWSLambdaBasicExecutionRole")];
        managed.extend(job_policies.clone());
        add(
            "FunctionRole",
            role(None, "lambda.amazonaws.com", managed, job_may.clone()),
        );
        add(
            "Function",
            json!({
                "Type": "AWS::Lambda::Function",
                "DependsOn": "FunctionLogs",
                "Properties": {
                    "FunctionName": function,
                    "PackageType": "Image",
                    "Code": {"ImageUri": stack.image},
                    "Architectures": ["arm64"],
                    "MemorySize": lambda.memory_mb,
                    "Timeout": lambda.timeout,
                    "Role": get("FunctionRole", "Arn"),
                },
            }),
        );
        // A job that fails is not run again behind the schedule's back.
        add(
            "FunctionRetries",
            json!({"Type": "AWS::Lambda::EventInvokeConfig", "Properties": {
                "FunctionName": {"Ref": "Function"}, "Qualifier": "$LATEST", "MaximumRetryAttempts": 0,
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow", "Action": "lambda:InvokeFunction", "Resource": get("Function", "Arn"),
        }));
        log_groups.push(("Function", "FunctionLogs"));
    }

    if let Some(fargate) = &infra.fargate {
        let family = name_in(&fargate.task_definition, "task-definition/");
        add(
            "Cluster",
            json!({"Type": "AWS::ECS::Cluster", "Properties": {
                "ClusterName": name_in(&fargate.cluster, "cluster/"),
            }}),
        );
        add("TaskLogs", logs(format!("/ecs/{family}")));
        add(
            "ExecutionRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                vec![aws_policy("service-role/AmazonECSTaskExecutionRolePolicy")],
                Vec::new(),
            ),
        );
        add(
            "TaskRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                job_policies.clone(),
                job_may.clone(),
            ),
        );
        add(
            "TaskDefinition",
            json!({"Type": "AWS::ECS::TaskDefinition", "Properties": {
                "Family": family,
                "RequiresCompatibilities": ["FARGATE"],
                "NetworkMode": "awsvpc",
                // The smallest size: each schedule sets its job's own.
                "Cpu": "256",
                "Memory": "512",
                "RuntimePlatform": {"CpuArchitecture": "ARM64", "OperatingSystemFamily": "LINUX"},
                "ExecutionRoleArn": get("ExecutionRole", "Arn"),
                "TaskRoleArn": get("TaskRole", "Arn"),
                "ContainerDefinitions": [{
                    "Name": fargate.container,
                    "Image": stack.image,
                    "Essential": true,
                    "LogConfiguration": {"LogDriver": "awslogs", "Options": {
                        "awslogs-group": {"Ref": "TaskLogs"},
                        "awslogs-region": {"Ref": "AWS::Region"},
                        "awslogs-stream-prefix": "job",
                    }},
                }],
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "ecs:RunTask",
            // Any revision of this family, on this cluster only.
            "Resource": {"Fn::Sub": format!(
                "arn:${{AWS::Partition}}:ecs:${{AWS::Region}}:${{AWS::AccountId}}:task-definition/{family}:*"
            )},
            "Condition": {"ArnEquals": {"ecs:cluster": get("Cluster", "Arn")}},
        }));
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "iam:PassRole",
            "Resource": [get("ExecutionRole", "Arn"), get("TaskRole", "Arn")],
            "Condition": {"StringEquals": {"iam:PassedToService": "ecs-tasks.amazonaws.com"}},
        }));
        log_groups.push(("Task", "TaskLogs"));
    }

    add(
        "SchedulerRole",
        role(
            Some(name_in(&infra.scheduler_role, ":role/")),
            "scheduler.amazonaws.com",
            Vec::new(),
            scheduler_may,
        ),
    );

    // Alerts: a topic for each importance that names someone, and an alarm on the
    // status line every job ends with (`{"ucnb_job":…,"status":…,"importance":…}`).
    let mut loudest = None;
    for level in LEVELS {
        let Some(subscribers) = stack.alerts.get(level) else {
            continue;
        };
        let title = format!("{}{}", level[..1].to_uppercase(), &level[1..]);
        let topic = format!("{title}Topic");
        loudest.get_or_insert(topic.clone());
        add(
            &topic,
            json!({"Type": "AWS::SNS::Topic", "Properties": {
                // A topic's name may not hold the `.` a schedule group's may.
                "TopicName": format!("{group}-{level}").replace('.', "-"),
                "Subscription": subscribers.iter().map(|s| json!({
                    "Protocol": s.protocol, "Endpoint": s.endpoint,
                })).collect::<Vec<_>>(),
            }}),
        );
        let metric = format!("{group}-failed-{level}");
        for (on, group_name) in &log_groups {
            add(
                &format!("{title}Failed{on}"),
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": group_name},
                    "FilterPattern": format!("{{ ($.importance = \"{level}\") && ($.status != \"ok\") }}"),
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
        }
        add(
            &format!("{title}Alarm"),
            alarm(
                &metric,
                &format!(
                    "A ucnb job of importance {level} did not end ok. To see which and why: ucnb jobs status --failed"
                ),
                &topic,
            ),
        );
    }

    // A run the platform itself ended leaves no status line: those go to the loudest
    // topic there is, since which job it was is not known here.
    if let Some(topic) = &loudest {
        if infra.lambda.is_some() {
            let metric = format!("{group}-killed");
            add(
                "KilledFunction",
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": "FunctionLogs"},
                    // What Lambda writes when it ends a run for time or memory.
                    "FilterPattern": "?\"Task timed out\" ?\"Runtime.ExitError\"",
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
            add(
                "KilledAlarm",
                alarm(
                    &metric,
                    "Lambda ended a ucnb job itself (its own time or memory limit): the job left no record. To see what is missing: ucnb jobs status --failed",
                    topic,
                ),
            );
        }
        if infra.fargate.is_some() {
            add(
                "KilledTask",
                json!({"Type": "AWS::Events::Rule", "Properties": {
                    "Description": "A ucnb job's task was stopped by the platform, or never started",
                    "EventPattern": {
                        "source": ["aws.ecs"],
                        "detail-type": ["ECS Task State Change"],
                        "detail": {
                            "clusterArn": [get("Cluster", "Arn")],
                            "lastStatus": ["STOPPED"],
                            // 1, 124 and 125 are ucnb's own: it has said why itself.
                            "$or": [
                                {"containers": {"exitCode": [{"anything-but": [0, 1, 124, 125]}]}},
                                {"stopCode": ["TaskFailedToStart"]},
                            ],
                        },
                    },
                    "Targets": [{"Arn": {"Ref": topic}, "Id": "topic"}],
                }}),
            );
            add(
                "KilledTaskMayTell",
                json!({"Type": "AWS::SNS::TopicPolicy", "Properties": {
                    "Topics": [{"Ref": topic}],
                    // A policy of our own replaces the one that let this account's
                    // alarms publish: say that again beside the rule.
                    "PolicyDocument": {"Version": "2012-10-17", "Statement": [{
                        "Effect": "Allow",
                        "Principal": {"Service": "events.amazonaws.com"},
                        "Action": "sns:Publish",
                        "Resource": {"Ref": topic},
                        // No Condition here: EventBridge cannot publish to a topic whose
                        // policy has one for it (AWS's own note).
                    }, {
                        "Effect": "Allow",
                        "Principal": {"Service": "cloudwatch.amazonaws.com"},
                        "Action": "sns:Publish",
                        "Resource": {"Ref": topic},
                        "Condition": {"ArnLike": {"aws:SourceArn": {"Fn::Sub":
                            "arn:${AWS::Partition}:cloudwatch:${AWS::Region}:${AWS::AccountId}:alarm:*"}}},
                    }]},
                }}),
            );
        }
    }

    // A network for Fargate jobs: nothing can reach in, and they reach out through one
    // NAT gateway, to HTTPS only.
    let mut outputs = Map::new();
    if let Some(network) = &stack.network {
        let tag = |name: &str| json!([{"Key": "Name", "Value": format!("{group}-{name}")}]);
        let zones = usize::from(network.zones);
        // One /24 for the NAT gateway's public subnet, then one per zone.
        let block =
            |n: usize| json!({"Fn::Select": [n, {"Fn::Cidr": [network.cidr, zones + 1, 8]}]});
        let zone = |n: usize| json!({"Fn::Select": [n, {"Fn::GetAZs": ""}]});
        add(
            "Network",
            json!({"Type": "AWS::EC2::VPC", "Properties": {
                "CidrBlock": network.cidr, "EnableDnsSupport": true, "EnableDnsHostnames": true,
                "Tags": tag("network"),
            }}),
        );
        add(
            "Gateway",
            json!({"Type": "AWS::EC2::InternetGateway", "Properties": {"Tags": tag("gateway")}}),
        );
        add(
            "GatewayAttached",
            json!({"Type": "AWS::EC2::VPCGatewayAttachment", "Properties": {
                "VpcId": {"Ref": "Network"}, "InternetGatewayId": {"Ref": "Gateway"},
            }}),
        );
        add(
            "PublicSubnet",
            json!({"Type": "AWS::EC2::Subnet", "Properties": {
                "VpcId": {"Ref": "Network"}, "CidrBlock": block(0), "AvailabilityZone": zone(0),
                "MapPublicIpOnLaunch": false, "Tags": tag("public"),
            }}),
        );
        add(
            "PublicRoutes",
            json!({"Type": "AWS::EC2::RouteTable", "Properties": {
                "VpcId": {"Ref": "Network"}, "Tags": tag("public"),
            }}),
        );
        add(
            "PublicWayOut",
            json!({"Type": "AWS::EC2::Route", "DependsOn": "GatewayAttached", "Properties": {
                "RouteTableId": {"Ref": "PublicRoutes"}, "DestinationCidrBlock": "0.0.0.0/0",
                "GatewayId": {"Ref": "Gateway"},
            }}),
        );
        add(
            "PublicSubnetRoutes",
            json!({"Type": "AWS::EC2::SubnetRouteTableAssociation", "Properties": {
                "SubnetId": {"Ref": "PublicSubnet"}, "RouteTableId": {"Ref": "PublicRoutes"},
            }}),
        );
        add(
            "NatAddress",
            json!({"Type": "AWS::EC2::EIP", "DependsOn": "GatewayAttached", "Properties": {"Domain": "vpc"}}),
        );
        add(
            "Nat",
            json!({"Type": "AWS::EC2::NatGateway", "Properties": {
                "SubnetId": {"Ref": "PublicSubnet"}, "AllocationId": get("NatAddress", "AllocationId"),
                "Tags": tag("nat"),
            }}),
        );
        add(
            "PrivateRoutes",
            json!({"Type": "AWS::EC2::RouteTable", "Properties": {
                "VpcId": {"Ref": "Network"}, "Tags": tag("private"),
            }}),
        );
        add(
            "PrivateWayOut",
            json!({"Type": "AWS::EC2::Route", "Properties": {
                "RouteTableId": {"Ref": "PrivateRoutes"}, "DestinationCidrBlock": "0.0.0.0/0",
                "NatGatewayId": {"Ref": "Nat"},
            }}),
        );
        let mut subnets = Vec::new();
        for n in 1..=zones {
            let name = format!("PrivateSubnet{n}");
            add(
                &name,
                json!({"Type": "AWS::EC2::Subnet", "Properties": {
                    "VpcId": {"Ref": "Network"}, "CidrBlock": block(n), "AvailabilityZone": zone(n - 1),
                    "MapPublicIpOnLaunch": false, "Tags": tag(&format!("private-{n}")),
                }}),
            );
            add(
                &format!("{name}Routes"),
                json!({"Type": "AWS::EC2::SubnetRouteTableAssociation", "Properties": {
                    "SubnetId": {"Ref": name}, "RouteTableId": {"Ref": "PrivateRoutes"},
                }}),
            );
            subnets.push(json!({"Ref": name}));
        }
        // S3 stays on AWS's own network, and is not paid for through the NAT gateway.
        add(
            "S3Endpoint",
            json!({"Type": "AWS::EC2::VPCEndpoint", "Properties": {
                "VpcId": {"Ref": "Network"}, "VpcEndpointType": "Gateway",
                "ServiceName": {"Fn::Sub": "com.amazonaws.${AWS::Region}.s3"},
                "RouteTableIds": [{"Ref": "PrivateRoutes"}],
            }}),
        );
        add(
            "JobsSecurityGroup",
            json!({"Type": "AWS::EC2::SecurityGroup", "Properties": {
                "GroupDescription": "ucnb jobs: nothing in, HTTPS out",
                "VpcId": {"Ref": "Network"},
                "SecurityGroupEgress": [{
                    "IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "CidrIp": "0.0.0.0/0",
                    "Description": "HTTPS out",
                }],
                "Tags": tag("jobs"),
            }}),
        );
        outputs.insert(
            "Subnets".into(),
            json!({
                "Description": "For fargate.subnets in infra/platform.yaml",
                "Value": {"Fn::Join": [",", subnets]},
            }),
        );
        outputs.insert(
            "SecurityGroup".into(),
            json!({
                "Description": "For fargate.security_groups in infra/platform.yaml",
                "Value": {"Ref": "JobsSecurityGroup"},
            }),
        );
    }

    let mut template = json!({
        "AWSTemplateFormatVersion": "2010-09-09",
        "Description": format!("ucnb jobs: where they run and who is told when one fails ({group}). Written by ucnb jobs infra: change infra/platform.yaml, not this."),
        "Resources": made,
    });
    if !outputs.is_empty() {
        template["Outputs"] = outputs.into();
    }
    Ok(template)
}

/// A template of its own for the image repository, which must hold the image before
/// the function and task definition in the main template can be made.
pub fn repository(infra: &Infra) -> Result<Value> {
    let name = infra
        .stack
        .as_ref()
        .and_then(|stack| stack.repository.as_ref())
        .context("infra/platform.yaml has no repository under stack: the ECR repository to make")?;
    let mut properties = json!({
        "RepositoryName": name,
        // A tag, once pushed, is that image for good.
        "ImageTagMutability": "IMMUTABLE",
        "ImageScanningConfiguration": {"ScanOnPush": true},
        "EncryptionConfiguration": {"EncryptionType": "AES256"},
        "LifecyclePolicy": {"LifecyclePolicyText": json!({"rules": [{
            "rulePriority": 1,
            "description": "Keep the last 30 images",
            "selection": {"tagStatus": "any", "countType": "imageCountMoreThan", "countNumber": 30},
            "action": {"type": "expire"},
        }]}).to_string()},
    });
    if let Some(lambda) = &infra.lambda {
        // Lambda pulls the image itself, as this one function and no other.
        properties["RepositoryPolicyText"] = json!({"Version": "2012-10-17", "Statement": [{
            "Sid": "LambdaPulls",
            "Effect": "Allow",
            "Principal": {"Service": "lambda.amazonaws.com"},
            "Action": ["ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer"],
            "Condition": {"StringLike": {"aws:sourceArn": lambda.function}},
        }]});
    }
    Ok(json!({
        "AWSTemplateFormatVersion": "2010-09-09",
        "Description": "ucnb jobs: the image repository. Written by ucnb jobs infra --repository: change infra/platform.yaml, not this.",
        "Resources": {"Repository": {
            "Type": "AWS::ECR::Repository",
            "DeletionPolicy": "Retain",
            "UpdateReplacePolicy": "Retain",
            "Properties": properties,
        }},
        "Outputs": {"Uri": {
            "Description": "Push the image here; stack.image is this with a tag",
            "Value": {"Fn::GetAtt": ["Repository", "RepositoryUri"]},
        }},
    }))
}

/// An alarm that tells a topic whenever a metric counts anything.
fn alarm(metric: &str, description: &str, topic: &str) -> Value {
    json!({"Type": "AWS::CloudWatch::Alarm", "Properties": {
        "AlarmName": metric,
        "AlarmDescription": description,
        "Namespace": "ucnb",
        "MetricName": metric,
        "Statistic": "Sum",
        "Period": 60,
        "EvaluationPeriods": 1,
        "Threshold": 0,
        "ComparisonOperator": "GreaterThanThreshold",
        "TreatMissingData": "notBreaching",
        "AlarmActions": [{"Ref": topic}],
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORM: &str = include_str!("../examples/jobs-repo/infra/platform.yaml");

    /// Every `Ref` and `Fn::GetAtt` in a value, as the names they point at.
    fn pointed_at(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    match (key.as_str(), inner) {
                        ("Ref", Value::String(name)) => out.push(name.clone()),
                        ("Fn::GetAtt", Value::Array(parts)) => {
                            out.push(parts[0].as_str().unwrap().to_owned())
                        }
                        ("DependsOn", Value::String(name)) => out.push(name.clone()),
                        _ => pointed_at(inner, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| pointed_at(item, out)),
            _ => {}
        }
    }

    #[test]
    fn the_example_platform_becomes_a_template_that_holds_together() {
        let infra: Infra = serde_norway::from_str(PLATFORM).unwrap();
        assert!(problems(&infra).is_empty(), "{:?}", problems(&infra));
        let template = template(&infra).unwrap();
        let made = template["Resources"].as_object().unwrap();
        // Named as the platform file's ARNs name them, so the schedules find them.
        assert_eq!(made["Function"]["Properties"]["FunctionName"], "ucnb-jobs");
        assert_eq!(
            made["Function"]["Properties"]["Architectures"],
            json!(["arm64"])
        );
        assert_eq!(made["Cluster"]["Properties"]["ClusterName"], "ucnb");
        assert_eq!(made["TaskDefinition"]["Properties"]["Family"], "ucnb");
        assert_eq!(
            made["SchedulerRole"]["Properties"]["RoleName"],
            "ucnb-scheduler"
        );
        assert_eq!(made["ScheduleGroup"]["Properties"]["Name"], "ucnb-jobs");
        assert_eq!(made["HistoryBucket"]["DeletionPolicy"], "Retain");
        assert!(made.contains_key("HistoryBucketPolicy"));
        // What a job may reach is what the file names, for both platforms alike.
        let may = &made["TaskRole"]["Properties"]["Policies"][0]["PolicyDocument"]["Statement"];
        assert_eq!(
            may,
            &made["FunctionRole"]["Properties"]["Policies"][0]["PolicyDocument"]["Statement"]
        );
        let may = may.to_string();
        assert!(may.contains("secret:ucnb/databricks-??????"), "{may}");
        assert!(
            may.contains(":s3:::trading-landing/prices*")
                && may.contains(r#"{"s3:prefix":["prices*"]}"#),
            "{may}"
        );
        assert!(
            may.contains(":s3:::risk-results/*") && may.contains("s3:PutObject"),
            "{may}"
        );
        assert!(!may.contains(r#""Resource":"*""#), "{may}");
        // The example's network is its own: none is made.
        assert!(!made.contains_key("Network") && template.get("Outputs").is_none());
        let repository = repository(&infra).unwrap();
        let made_there = &repository["Resources"]["Repository"]["Properties"];
        assert_eq!(made_there["RepositoryName"], "ucnb");
        assert_eq!(made_there["ImageTagMutability"], "IMMUTABLE");
        assert_eq!(
            made_there["RepositoryPolicyText"]["Statement"][0]["Condition"]["StringLike"]["aws:sourceArn"],
            "arn:aws:lambda:eu-west-1:123456789012:function:ucnb-jobs"
        );
        // A topic, a filter on each platform's log and an alarm for each level named;
        // nothing for a level nobody is told about.
        for level in ["Critical", "High"] {
            for part in ["Topic", "FailedFunction", "FailedTask", "Alarm"] {
                assert!(
                    made.contains_key(&format!("{level}{part}")),
                    "{level}{part}"
                );
            }
        }
        assert!(
            !made
                .keys()
                .any(|name| name.starts_with("Normal") || name.starts_with("Low"))
        );
        assert_eq!(
            made["CriticalFailedTask"]["Properties"]["FilterPattern"],
            "{ ($.importance = \"critical\") && ($.status != \"ok\") }"
        );
        // What the platform ends itself goes to the loudest topic.
        assert_eq!(
            made["KilledAlarm"]["Properties"]["AlarmActions"],
            json!([{"Ref": "CriticalTopic"}])
        );
        assert_eq!(
            made["KilledTask"]["Properties"]["Targets"][0]["Arn"],
            json!({"Ref": "CriticalTopic"})
        );
        // Everything pointed at is there.
        let mut names = Vec::new();
        pointed_at(&template, &mut names);
        for name in names {
            assert!(
                made.contains_key(&name) || name.starts_with("AWS::"),
                "{name} is not made"
            );
        }
        let text = template.to_string();
        for sub in text.split("${").skip(1) {
            let name = sub.split(['}', '.']).next().unwrap();
            assert!(
                made.contains_key(name) || name.starts_with("AWS::"),
                "${{{name}}} is not made"
            );
        }
    }

    #[test]
    fn a_platform_with_less_makes_less_and_mistakes_are_said() {
        // Lambda alone, nobody to tell, no bucket.
        let text = "region: eu-west-1\nschedule_group: g\nscheduler_role: arn:aws:iam::1:role/s\njob_root: /work\nlambda: {function: 'arn:aws:lambda:eu-west-1:1:function:f', memory_mb: 1024, timeout: 900}\nstack: {image: i}\n";
        let infra: Infra = serde_norway::from_str(text).unwrap();
        let made = template(&infra).unwrap();
        let mut names: Vec<&str> = made["Resources"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Function",
                "FunctionLogs",
                "FunctionRetries",
                "FunctionRole",
                "ScheduleGroup",
                "SchedulerRole"
            ]
        );

        assert!(
            repository(&infra)
                .unwrap_err()
                .to_string()
                .contains("no repository")
        );

        // A network of its own: private subnets behind one NAT gateway, nothing in.
        let with = text.replace(
            "{image: i}",
            "{image: i, network: {cidr: 10.40.0.0/16, zones: 3}}",
        );
        let with: Infra = serde_norway::from_str(&with).unwrap();
        let networked = template(&with).unwrap();
        let made = networked["Resources"].as_object().unwrap();
        for name in [
            "Network",
            "Nat",
            "PrivateSubnet1",
            "PrivateSubnet3",
            "S3Endpoint",
            "JobsSecurityGroup",
        ] {
            assert!(made.contains_key(name), "{name}");
        }
        assert!(!made.contains_key("PrivateSubnet4"));
        let group = &made["JobsSecurityGroup"]["Properties"];
        assert!(group.get("SecurityGroupIngress").is_none());
        assert_eq!(group["SecurityGroupEgress"][0]["ToPort"], 443);
        assert_eq!(
            networked["Outputs"]["Subnets"]["Value"]["Fn::Join"][1]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let mut names = Vec::new();
        pointed_at(&networked, &mut names);
        for name in names {
            assert!(
                made.contains_key(&name) || name.starts_with("AWS::"),
                "{name} is not made"
            );
        }

        // A role at a path keeps it; a group with a dot still names its topics rightly;
        // with a rule of its own on the topic, alarms may still publish to it.
        let pathed = include_str!("../examples/jobs-repo/infra/platform.yaml")
            .replace("role/ucnb-scheduler", "role/platform/ucnb-scheduler")
            .replace("schedule_group: ucnb-jobs", "schedule_group: ucnb.jobs");
        let pathed: Infra = serde_norway::from_str(&pathed).unwrap();
        let pathed = template(&pathed).unwrap();
        let made = &pathed["Resources"];
        assert_eq!(
            made["SchedulerRole"]["Properties"]["RoleName"],
            "ucnb-scheduler"
        );
        assert_eq!(made["SchedulerRole"]["Properties"]["Path"], "/platform/");
        assert_eq!(
            made["CriticalTopic"]["Properties"]["TopicName"],
            "ucnb-jobs-critical"
        );
        let may_tell =
            made["KilledTaskMayTell"]["Properties"]["PolicyDocument"]["Statement"].to_string();
        assert!(
            may_tell.contains("events.amazonaws.com")
                && may_tell.contains("cloudwatch.amazonaws.com"),
            "{may_tell}"
        );
        // EventBridge is refused by a topic whose grant to it carries a condition.
        let grants = &made["KilledTaskMayTell"]["Properties"]["PolicyDocument"]["Statement"];
        assert!(grants[0].get("Condition").is_none() && grants[1].get("Condition").is_some());

        // An ARN that says more than a name would make one thing and schedule another.
        let aliased: Infra =
            serde_norway::from_str(&text.replace("function:f'", "function:f:prod'")).unwrap();
        assert!(
            problems(&aliased)
                .join("\n")
                .contains("with no alias or version")
        );
        let revised = include_str!("../examples/jobs-repo/infra/platform.yaml")
            .replace("task-definition/ucnb", "task-definition/ucnb:7");
        let revised: Infra = serde_norway::from_str(&revised).unwrap();
        assert!(problems(&revised).join("\n").contains("with no revision"));

        let none: Infra = serde_norway::from_str(&text.replace("stack: {image: i}\n", "")).unwrap();
        assert!(
            template(&none)
                .unwrap_err()
                .to_string()
                .contains("no stack section")
        );
        let wrong = text.replace("{image: i}", "{image: i, alerts: {urgent: [], high: [{protocol: slack, endpoint: x}]}, network: {cidr: 10.0.0.0/8, zones: 4}, access: {secrets: ['*', 'arn:aws:secretsmanager:eu-west-1:1:secret:*', 'arn:aws:secretsmanager:eu-west-1:1:secret:ucnb/*', 'arn:aws:secretsmanager:*:1:secret:a-??????', 'arn:aws:secretsmanager:eu-west-1:1:secret:-??????'], read: ['*'], write: ['b/*']}}");
        let wrong: Infra = serde_norway::from_str(&wrong).unwrap();
        let said = problems(&wrong).join("\n");
        assert!(
            said.contains("\"urgent\" is not an importance") && said.contains("protocol \"slack\""),
            "{said}"
        );
        assert!(
            said.contains("alerts: urgent: name someone to tell"),
            "{said}"
        );
        assert!(template(&wrong).is_err());
        assert!(
            said.contains("from /16 to /22") && said.contains("zones must be"),
            "{said}"
        );
        assert_eq!(
            said.matches("must be one secret's ARN").count(),
            5,
            "{said}"
        );
        assert_eq!(said.matches("with no wildcards").count(), 2, "{said}");
    }
}
